//! `ducktape core`: the core a network votes on or adopted last and where this computer is with it,
//! the operator's word for a workspace that does not follow by itself, whether the voted files are
//! what the voted source builds here, and the files of a newer core put up for a vote.
use std::ffi::OsStr;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use abi::open::Open;
use abi::protocol::Source;
use abi::{BlobId, HashKind, role};
use blob::contract::Entry;
use clap::Subcommand;
use host::Layer;
use node_home::adopted::{self, Role, moves};
use noded::wire::{CORE_KIND, CoreBinary, CoreOffer};
use noded::{Client, Workspace};
use program_client::asks;
use serde_json::{Value, json};

use crate::{Put, Sentence as _, blob_id, blob_json};
use unsigned::{Beside, beside};

mod unsigned;

const PAGE: u32 = 100;
const GIT_REMOTE: &str = "git-remote-duck";

#[derive(Subcommand)]
pub enum CoreVerb {
    #[command(
        about = "let this workspace's node and halo become the core the network adopted last, in \
                 their turn, where follow_core is false: a node that runs sees it at its next block"
    )]
    Accept,
    #[command(
        about = "let this workspace's node and halo run the file they are started with from the \
                 next start on, in place of the core that worked here last, until they become a \
                 voted core again, which one that follows the vote does at its next block unless \
                 that core failed here by itself: set follow_core = false in node.toml first to \
                 stay on the file. It takes back every accept said here before. The way on for a computer whose core cannot run the next block \
                 and that finds the newer one nowhere: say this, then start the newer file"
    )]
    UseInstalled,
    #[command(
        about = "build the voted core again from the commit and the inputs its vote names, and \
                 print for each platform's node and halo whether the file is the voted one (same), \
                 that program under another code signature, whose this does not check (signed), \
                 another (different), or not one this computer builds (unbuilt). It checks the \
                 cores still voted on, or the adopted one while none is. The build runs that \
                 commit's own code as you, and reads of the vote only the inputs that code \
                 declares. It fails where a file is different or a vote could not be checked, \
                 whose reason stands under `unchecked`"
    )]
    Check {
        #[arg(
            long,
            help = "a folder ops/toolchain installed, to build with [default: install one for this check]"
        )]
        toolchain: Option<PathBuf>,
    },
    #[command(
        about = "say whether two files of a node or halo are one and the same (same), a Mac's that \
                 differ in their code signature alone (signed), or different, which fails. It asks \
                 no network"
    )]
    Compare { built: PathBuf, other: PathBuf },
    #[command(
        about = "put on the network the node and halo of each platform that the connected node's \
                 release channel offers, and print the motion that names them, as JSON for the \
                 validators program's vote or, where it has one, its ask. The node reads the \
                 channel, so only a core the release key signed gets this far. It fails before it \
                 puts anything where the channel offers another commit, or a core older than the \
                 node's own"
    )]
    Put {
        #[arg(help = "the commit the core was built from, whole, as it was tried")]
        commit: String,
    },
}

/// The network's validators program, asked in its own schema's JSON: a question it does not have is
/// one it does not answer yet.
struct Valset<'a> {
    client: &'a Client,
    workspace: &'a Workspace,
}

impl Valset<'_> {
    async fn asked(&self, query: &Value) -> Result<Option<Value>, String> {
        let status = self.client.status().await.sentence()?;
        let identity = self.workspace.identity().sentence()?;
        let program = status.roles.bound(role::VALIDATORS);
        let program = program.map_err(|refusal| refusal.sentence)?;
        let valset =
            crate::json::of_role(self.workspace, self.client, &status, role::VALIDATORS).await?;
        let Ok(request) = valset.encode_query(query) else {
            return Ok(None);
        };
        let layer = Layer::Preconfirmed;
        let answer =
            crate::json::ask(self.client, &identity, &status, program, request, layer).await?;
        crate::json::reply(&valset, program, &answer).map(Some)
    }

    async fn waiting(&self) -> Result<Vec<Value>, String> {
        let mut cores = Vec::new();
        let mut after = Value::Null;
        loop {
            let page = asks::validators::waiting(after, PAGE);
            let Some(answer) = self.asked(&page).await? else {
                return Ok(cores);
            };
            let page = &answer["waiting"]["page"];
            let waiting = page["items"].as_array().into_iter().flatten();
            cores.extend(waiting.filter_map(voted_core));
            after = page["next"].clone();
            if after.is_null() {
                return Ok(cores);
            }
        }
    }

    async fn turns(&self) -> Result<Value, String> {
        let answer = self.asked(&asks::validators::turns()).await?;
        Ok(answer.map_or(Value::Null, |answer| answer["turns"].clone()))
    }

    async fn adopted(&self, turns: &Value) -> Result<Value, String> {
        let version = match turns["version"].as_u64() {
            Some(version) => version,
            None => {
                let height = self.client.status().await.sentence()?.height;
                let at = asks::validators::protocol_at(height);
                let at = self.asked(&at).await?.unwrap_or_default();
                let version = at["protocol_at"]["version"].as_u64();
                version.ok_or("this network's validators program names no protocol version")?
            }
        };
        let core = asks::validators::core(version);
        let core = self.asked(&core).await?.unwrap_or_default();
        Ok(core["core"].clone())
    }
}

fn voted_core(waiting: &Value) -> Option<Value> {
    let voted = waiting["motion"].get("core_update")?;
    let mut core = voted.clone();
    core["voters"] = waiting["voters"].clone();
    Some(core)
}

fn named_here(core: &Value) -> Result<Vec<BlobId>, String> {
    let platform = adopted::platform();
    let mut platforms = core["platforms"].as_array().into_iter().flatten();
    let named = platforms.find(|named| named["name"] == platform.as_str());
    let named = named.ok_or(format!(
        "the network adopted no core for {platform}, this computer's platform"
    ))?;
    [Role::Node, Role::Halo]
        .into_iter()
        .map(|role| blob_of(named, role))
        .collect()
}

fn field(role: Role) -> &'static str {
    match role {
        Role::Node => "node",
        Role::Halo => "halo",
    }
}

fn blob_of(platform: &Value, role: Role) -> Result<BlobId, String> {
    let hex = platform[field(role)]["blob"]["sha256"].as_str();
    let hex = hex.ok_or("the vote names a file by no sha256")?;
    blob_id(&format!("sha256:{hex}"))
}

pub async fn talk(
    workspace: &Workspace,
    client: &Client,
    verb: Option<CoreVerb>,
) -> Result<(), String> {
    let valset = Valset { client, workspace };
    match verb {
        None => {
            let turns = valset.turns().await?;
            let shown = json!({
                "waiting": valset.waiting().await?,
                "adopted": valset.adopted(&turns).await?,
                "turns": turns,
                "workspace": here(workspace)?,
            });
            printed(&shown)
        }
        Some(CoreVerb::Accept) => {
            let adopted = valset.adopted(&valset.turns().await?).await?;
            let named = named_here(&adopted)?;
            moves::accept(workspace.dir(), &named).sentence()?;
            printed(&here(workspace)?)
        }
        Some(CoreVerb::UseInstalled) => {
            for role in [Role::Node, Role::Halo] {
                moves::runs_the_file_it_is_started_with(workspace.dir(), role).sentence()?;
            }
            printed(&here(workspace)?)
        }
        Some(CoreVerb::Check { toolchain }) => {
            let mut cores = valset.waiting().await?;
            if cores.is_empty() {
                let turns = valset.turns().await?;
                let mut adopted = valset.adopted(&turns).await?;
                if adopted.is_null() {
                    return Err("the network votes on no core and adopted none".to_owned());
                }
                adopted["source"] = turns["source"].clone();
                cores.push(adopted);
            }
            let scratch = workspace.dir().join(node_home::names::CORE_CHECK);
            let check = async |core: &Value| {
                let checked = checked(&scratch, core, toolchain.as_deref(), client).await;
                std::fs::remove_dir_all(&scratch).ok();
                checked
            };
            each_checked(&cores, check, printed).await
        }
        Some(CoreVerb::Put { commit }) => {
            let tried = adopted::commit(&commit).ok_or("a core is named by its whole commit id")?;
            let previous = valset.asked(&asks::validators::decisions()).await?;
            let previous = previous
                .ok_or("this network's validators program is from before it could move to a core by vote: update it first")?;
            let offer = client.core_offered(Vec::new()).await.sentence()?;
            let source = client.core_source().await.sentence()?.source;
            let motion = motion(&previous["decisions"], tried, &offer, source.as_ref())?;
            for binary in binaries(&offer) {
                put(workspace, client, binary).await?;
            }
            printed(&motion)
        }
        Some(CoreVerb::Compare { .. }) => unreachable!("handled before the client is built"),
    }
}

pub fn compare(built: &Path, other: &Path) -> Result<(), String> {
    let read =
        |file: &Path| std::fs::read(file).map_err(|error| format!("{}: {error}", file.display()));
    let told = beside(&read(built)?, &read(other)?);
    println!("{}", told.word());
    match told {
        Beside::Same | Beside::Signed => Ok(()),
        Beside::Different => Err(format!(
            "{} is not the program {} is",
            other.display(),
            built.display()
        )),
    }
}

fn binaries(offer: &CoreOffer) -> impl Iterator<Item = &CoreBinary> {
    let platforms = offer.platforms.iter();
    platforms.flat_map(|platform| [&platform.node, &platform.halo])
}

fn motion(
    previous: &Value,
    tried: BlobId,
    offer: &CoreOffer,
    source: Option<&Open<Source>>,
) -> Result<Value, String> {
    if offer.commit != Some(tried) {
        let offered = offer.commit.map(|commit| hex::encode(commit.digest()));
        let offered = offered.unwrap_or_else(|| "a core whose commit it does not say".to_owned());
        return Err(format!(
            "the release channel offers {offered}, not the core that was tried"
        ));
    }
    if offer.platforms.is_empty() {
        return Err("the core the release channel offers is older than the node's own, and no network goes back to it".to_owned());
    }
    let source = source.and_then(Open::read);
    let source = source
        .filter(|source| source.commit == tried)
        .ok_or("the release channel does not say what this core was built from")?;
    let named = |binary: &CoreBinary| asks::core_binary(blob_json(&binary.blob), binary.len);
    let platforms = offer.platforms.iter().map(|platform| {
        let (node, halo) = (named(&platform.node), named(&platform.halo));
        asks::core_platform(&platform.name, node, halo)
    });
    let inputs = source.inputs.iter();
    let inputs = inputs.map(|input| asks::core_input(&input.name, &input.value));
    let mut vote = asks::validators::core_update(
        previous,
        platforms.collect::<Vec<_>>(),
        &source.repository,
        blob_json(&source.commit),
        inputs.collect::<Vec<_>>(),
        source.executes,
    );
    Ok(vote["vote"].take())
}

/// Has the node take a file from its release channel and put it, unless the network holds it.
async fn put(workspace: &Workspace, client: &Client, binary: &CoreBinary) -> Result<(), String> {
    if client.blobs_held(&[binary.blob]).await.sentence()? == [true] {
        return Ok(());
    }
    client.core_offered(vec![binary.blob]).await.sentence()?;
    let framing = blob::header(CORE_KIND, binary.len).len() as u64;
    let entry = Entry {
        id: binary.blob,
        len: framing + binary.len,
        kind: CORE_KIND.to_owned(),
    };
    let put = Put::signed(workspace, client, vec![entry]).await?;
    let (_, receipt) = client.land_kept(&put.frame).await.sentence()?;
    put.held(client, Put::bundle(receipt)?).await.map(drop)
}

async fn each_checked(
    cores: &[Value],
    check: impl AsyncFn(&Value) -> Result<Checked, String>,
    mut tell: impl FnMut(&Value) -> Result<(), String>,
) -> Result<(), String> {
    let (mut differ, mut unchecked) = (0, 0);
    for core in cores {
        match check(core).await {
            Ok(checked) => {
                differ += usize::from(checked.differs);
                tell(&checked.report)?;
            }
            Err(why) => {
                unchecked += 1;
                let platforms = &core["platforms"];
                tell(
                    &json!({ "source": core["source"], "platforms": platforms, "unchecked": why }),
                )?;
            }
        }
    }
    match (differ, unchecked) {
        (0, 0) => Ok(()),
        (0, _) => Err("a voted core could not be checked here".to_owned()),
        _ => Err("a voted file is not what its source builds here".to_owned()),
    }
}

fn printed(value: &Value) -> Result<(), String> {
    println!("{}", serde_json::to_string_pretty(value).sentence()?);
    Ok(())
}

fn here(workspace: &Workspace) -> Result<Value, String> {
    let dir = workspace.dir();
    let kept = |role| {
        let moves = moves::read(dir, role).sentence()?;
        let worked = moves.as_ref().and_then(|moves| moves.worked);
        let tries = moves.and_then(|moves| moves.tries).map(|tried| {
            let (step, why) = match tried.step {
                moves::Step::Next => ("next", None),
                moves::Step::Started => ("started", None),
                moves::Step::Failed { why } => ("went_back", Some(why)),
            };
            json!({ "core": blob_json(&tried.core), "step": step, "why": why })
        });
        Ok::<Value, String>(json!({ "worked": worked.as_ref().map(blob_json), "tries": tries }))
    };
    let accepted = moves::accepted(dir).sentence()?;
    Ok(json!({
        "platform": adopted::platform(),
        "follows": workspace.settings().sentence()?.follows_the_core(),
        "accepted": accepted.iter().map(blob_json).collect::<Vec<_>>(),
        "node": kept(Role::Node)?,
        "halo": kept(Role::Halo)?,
    }))
}

struct Checked {
    report: Value,
    differs: bool,
}

async fn checked(
    scratch: &Path,
    core: &Value,
    toolchain: Option<&Path>,
    client: &Client,
) -> Result<Checked, String> {
    let source = &core["source"];
    if source.is_null() {
        return Err(
            "the vote names no source, so nothing here can tell what its files are built from"
                .to_owned(),
        );
    }
    let built = scratch.join("built");
    built_from(scratch, &built, source, toolchain)?;
    let said = std::fs::read(built.join("source.json"));
    let said = said.map_or(Value::Null, |said| {
        serde_json::from_slice(&said).unwrap_or_default()
    });
    let voted = async |voted: BlobId| {
        let framed = client.blob(voted).await.sentence()?;
        framed.ok_or(format!(
            "the network holds no file {}",
            blob::name_of(&voted)
        ))
    };
    compared(core, &built, &said, voted).await
}

async fn compared(
    core: &Value,
    built: &Path,
    said: &Value,
    voted: impl AsyncFn(BlobId) -> Result<Vec<u8>, String>,
) -> Result<Checked, String> {
    let mut differs = false;
    let mut platforms = Vec::new();
    for platform in core["platforms"].as_array().into_iter().flatten() {
        let name = platform["name"].as_str().unwrap_or_default();
        let mut told = json!({ "name": name });
        for (role, program) in [(Role::Node, "ducktape"), (Role::Halo, "halo")] {
            let file = std::fs::read(built.join(format!("{program}-{name}")));
            told[field(role)] = match file {
                Err(_) => "unbuilt".into(),
                Ok(file) => {
                    let held = held_against(&file, blob_of(platform, role)?, &voted).await?;
                    differs |= held == Beside::Different;
                    held.word().into()
                }
            };
        }
        platforms.push(told);
    }
    let executes = match said["executes"].is_null() {
        true => "unbuilt",
        false if said["executes"] == core["source"]["executes"] => "same",
        false => "different",
    };
    differs |= executes == "different";
    let source = &core["source"];
    let report = json!({ "source": source, "executes": executes, "platforms": platforms });
    Ok(Checked { report, differs })
}

/// A vote names a file by its hash, which tells the same one. Only a Mac's has to be read to tell its signature from it.
async fn held_against(
    built: &[u8],
    named: BlobId,
    voted: impl AsyncFn(BlobId) -> Result<Vec<u8>, String>,
) -> Result<Beside, String> {
    if kept_as(built) == Some(named) {
        return Ok(Beside::Same);
    }
    if !unsigned::is_of_a_mac(built) {
        return Ok(Beside::Different);
    }
    let framed = voted(named).await?;
    let (_, file) = blob::parse(&framed).ok_or("the voted file is no framed blob")?;
    Ok(beside(built, file))
}

fn kept_as(file: &[u8]) -> Option<BlobId> {
    let framed = blob::frame(CORE_KIND, file).ok()?;
    blob::id_of(HashKind::Sha256, &framed).ok()
}

fn built_from(
    scratch: &Path,
    built: &Path,
    source: &Value,
    toolchain: Option<&Path>,
) -> Result<(), String> {
    let tools = scratch.join("tools");
    std::fs::create_dir_all(&tools).sentence()?;
    symlink(std::env::current_exe().sentence()?, tools.join(GIT_REMOTE)).sentence()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(&path)));
    let path = path.sentence()?;
    let repository = source["repository"].as_str().unwrap_or_default();
    let commit = &source["commit"];
    let commit = commit["sha1"].as_str().or(commit["sha256"].as_str());
    let commit = commit.ok_or("the vote names no commit")?;
    let checkout = scratch.join("core");
    let mut clone = Command::new("git");
    clone
        .args(["clone", "--no-checkout", "--"])
        .arg(repository)
        .arg(&checkout);
    ran(clone.env("PATH", &path))?;
    let mut switch = Command::new("git");
    switch.arg("-C").arg(&checkout);
    switch.args(["checkout", "--detach", commit]);
    ran(switch.env("PATH", &path))?;
    let inputs = inputs_of(source, &declared(&checkout, &path)?)?;
    let mut build = builder(&checkout, &path);
    build.arg(built).envs(inputs);
    build.env("CARGO_TARGET_DIR", scratch.join("target"));
    if let Some(toolchain) = toolchain {
        build.env("TOOLCHAIN", std::path::absolute(toolchain).sentence()?);
    }
    ran(&mut build)
}

fn builder(checkout: &Path, path: &OsStr) -> Command {
    let mut build = Command::new(checkout.join("ops/build-core.sh"));
    build.current_dir(checkout).env_clear().env("PATH", path);
    let kept = ["HOME", "TMPDIR", "DEVELOPER_DIR"].map(|name| (name, std::env::var_os(name)));
    build.envs(
        kept.into_iter()
            .filter_map(|(name, value)| Some((name, value?))),
    );
    build
}

fn declared(checkout: &Path, path: &OsStr) -> Result<Vec<String>, String> {
    let said = builder(checkout, path)
        .arg("--inputs")
        .output()
        .sentence()?;
    match said.status.success() {
        true => {
            let names = String::from_utf8(said.stdout).sentence()?;
            Ok(names.lines().map(str::to_owned).collect())
        }
        false => Err("the voted commit does not say which inputs its build reads".to_owned()),
    }
}

fn inputs_of(source: &Value, declared: &[String]) -> Result<Vec<(String, String)>, String> {
    let inputs = source["inputs"].as_array().into_iter().flatten();
    inputs
        .map(|input| {
            let name = input["name"].as_str().unwrap_or_default().to_owned();
            let value = input["value"].as_str().unwrap_or_default().to_owned();
            match declared.contains(&name) {
                true => Ok((name, value)),
                false => Err(format!(
                    "the vote sets {name:?}, which the build of its commit does not read as an input"
                )),
            }
        })
        .collect()
}

fn ran(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .map_err(|error| format!("{program}: {error}"))?;
    match status.success() {
        true => Ok(()),
        false => Err(format!("{program} ended with {status}")),
    }
}

#[cfg(test)]
mod tests {
    use abi::open::Later;
    use abi::protocol::{Binary, Input, Platform};
    use borsh::schema::BorshSchemaContainer;
    use futures::executor::block_on;
    use noded::wire::CorePlatform;

    use super::*;

    async fn unread(_: BlobId) -> Result<Vec<u8>, String> {
        panic!("a file is read only where the vote may name it signed")
    }

    fn voted(node: &BlobId, halo: &BlobId, name: &str) -> Value {
        json!({
            "name": name,
            "node": { "blob": blob_json(node), "len": 4 },
            "halo": { "blob": blob_json(halo), "len": 4 },
        })
    }

    #[test]
    fn a_check_tells_the_voted_files_apart_from_other_ones_and_from_ones_not_built_here() {
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [("ducktape-here", "node"), ("halo-here", "halo")] {
            std::fs::write(dir.path().join(file), body).unwrap();
        }
        let (node, halo) = (kept_as(b"node").unwrap(), kept_as(b"halo").unwrap());
        let source = json!({ "executes": 12 });
        let core = json!({
            "platforms": [voted(&node, &halo, "here"), voted(&node, &halo, "elsewhere")],
            "source": source,
        });
        let told = block_on(compared(&core, dir.path(), &source, unread)).unwrap();
        assert!(!told.differs);
        assert_eq!(
            told.report["platforms"],
            json!([
                { "name": "here", "node": "same", "halo": "same" },
                { "name": "elsewhere", "node": "unbuilt", "halo": "unbuilt" },
            ])
        );
        let core = json!({ "platforms": [voted(&node, &node, "here")], "source": source });
        let newer = json!({ "executes": 13 });
        let told = block_on(compared(&core, dir.path(), &newer, unread)).unwrap();
        assert!(told.differs);
        assert_eq!(told.report["executes"], "different");
        let platform = &told.report["platforms"][0];
        assert_eq!(
            (&platform["node"], &platform["halo"]),
            (&json!("same"), &json!("different"))
        );
    }

    #[test]
    fn a_macs_voted_file_is_read_to_tell_its_publishers_signature_from_another_program() {
        let dir = tempfile::tempdir().unwrap();
        let of = |code: &[u8], signature: &[u8]| unsigned::tests::program(code, signature);
        for (file, code) in [("ducktape-here", b"node"), ("halo-here", b"halo")] {
            std::fs::write(dir.path().join(file), of(code, b"a hash")).unwrap();
        }
        let signed = [of(b"node", &[7; 64]), of(b"hal0", &[7; 64])];
        let ids = signed.each_ref().map(|file| kept_as(file).unwrap());
        let source = json!({ "executes": 12 });
        let core = json!({ "platforms": [voted(&ids[0], &ids[1], "here")], "source": source });
        let held = async |id: BlobId| -> Result<Vec<u8>, String> {
            let file = signed.iter().zip(ids).find(|(_, named)| *named == id);
            Ok(blob::frame(CORE_KIND, file.unwrap().0).unwrap())
        };
        let told = block_on(compared(&core, dir.path(), &source, held)).unwrap();
        assert!(told.differs, "the halo is another program");
        assert_eq!(
            told.report["platforms"],
            json!([{ "name": "here", "node": "signed", "halo": "different" }])
        );
        let gone = async |_: BlobId| -> Result<Vec<u8>, String> {
            Err("the network holds it no more".to_owned())
        };
        let told = block_on(compared(&core, dir.path(), &source, gone));
        assert!(
            told.is_err(),
            "a file nobody could read is no other program"
        );
    }

    #[test]
    fn a_vote_that_cannot_be_checked_is_told_and_the_ones_after_it_are_checked_all_the_same() {
        let told = |differs| Checked {
            report: json!({ "executes": "same" }),
            differs,
        };
        let cores = [json!({ "source": null }), json!({ "source": 1 })];
        let run = |differs| {
            let mut reports = Vec::new();
            let check = async |core: &Value| match core["source"].is_null() {
                true => Err("no source".to_owned()),
                false => Ok(told(differs)),
            };
            let ended = block_on(each_checked(&cores, check, |report| {
                reports.push(report.clone());
                Ok(())
            }));
            assert_eq!(reports[0]["unchecked"], "no source");
            assert_eq!(reports[1]["executes"], "same");
            ended.unwrap_err()
        };
        assert!(run(false).contains("could not be checked"));
        assert!(run(true).contains("not what its source builds"));
    }

    #[test]
    fn a_vote_sets_only_the_inputs_the_build_of_its_commit_declares() {
        let core = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let declared = declared(core.unwrap(), &path).unwrap();
        let with = |name: &str| {
            let input = json!({ "name": name, "value": "a" });
            inputs_of(&json!({ "inputs": [input] }), &declared)
        };
        let channel = "DUCKTAPE_PUBLISHED";
        assert_eq!(
            with(channel),
            Ok(vec![(channel.to_owned(), "a".to_owned())])
        );
        for name in ["BASH_ENV", "PATH", "RUSTC_WRAPPER", "HOME"] {
            assert!(with(name).unwrap_err().contains(name));
        }
    }

    #[derive(borsh::BorshSerialize, borsh::BorshSchema)]
    struct Update {
        previous: u64,
        platforms: Vec<Platform>,
        source: Later<Option<Open<Source>>>,
    }

    fn asked(source: Option<Source>) -> Value {
        update(Vec::new(), source)
    }

    fn update(platforms: Vec<Platform>, source: Option<Source>) -> Value {
        let update = Update {
            previous: 3,
            platforms,
            source: Later(source.map(Open::from)),
        };
        let schema = BorshSchemaContainer::for_type::<Update>();
        let bytes = abi::encode(&update);
        borsh_json::decode(&schema, schema.declaration(), "core_update", &bytes).unwrap()
    }

    #[test]
    fn a_waiting_vote_for_a_core_is_read_with_who_voted_and_any_other_vote_is_passed_over() {
        let commit = BlobId::Sha1([7; 20]);
        let motion = asked(Some(Source {
            repository: "duck://net/forge/core".to_owned(),
            commit,
            inputs: Vec::new(),
            executes: 12,
        }));
        let waiting = json!({ "motion": { "core_update": motion }, "voters": ["aa"] });
        let core = voted_core(&waiting).unwrap();
        assert_eq!(
            (&core["previous"], &core["voters"]),
            (&json!(3), &json!(["aa"]))
        );
        let source = &core["source"];
        assert_eq!(source["repository"], "duck://net/forge/core");
        assert_eq!(source["commit"], blob_json(&commit));
        assert_eq!(source["executes"], 12);
        let without = json!({ "motion": { "core_update": asked(None) }, "voters": [] });
        assert!(voted_core(&without).unwrap()["source"].is_null());
        let other = json!({ "motion": { "promote": { "key": "aa" } }, "voters": [] });
        assert_eq!(voted_core(&other), None);
    }

    #[test]
    fn the_core_that_was_tried_is_put_up_as_the_vote_names_it_and_no_other_is() {
        let tried = BlobId::Sha1([7; 20]);
        let (node, halo) = (BlobId::Sha256([1; 32]), BlobId::Sha256([2; 32]));
        let source = |commit| Source {
            repository: "duck://net/forge/core".to_owned(),
            commit,
            inputs: vec![Input {
                name: "DUCKTAPE_PUBLISHED".to_owned(),
                value: "https://channel".to_owned(),
            }],
            executes: 12,
        };
        let offer = CoreOffer {
            node: vec![9; 32],
            executes: 12,
            commit: Some(tried),
            platforms: vec![CorePlatform {
                name: "linux-x86_64".to_owned(),
                node: CoreBinary { blob: node, len: 4 },
                halo: CoreBinary { blob: halo, len: 5 },
            }],
        };
        let voted = Platform {
            name: "linux-x86_64".to_owned(),
            node: Binary { blob: node, len: 4 },
            halo: Binary { blob: halo, len: 5 },
        };
        let put_up = |offer: &CoreOffer, commit| {
            let source = Open::from(source(commit));
            motion(&json!(3), tried, offer, Some(&source))
        };
        assert_eq!(
            put_up(&offer, tried),
            Ok(json!({ "core_update": update(vec![voted], Some(source(tried))) }))
        );
        let another = BlobId::Sha1([8; 20]);
        let moved_on = CoreOffer {
            commit: Some(another),
            ..offer.clone()
        };
        let older = CoreOffer {
            platforms: Vec::new(),
            ..offer.clone()
        };
        for (refused, why) in [
            (put_up(&moved_on, another), "not the core that was tried"),
            (put_up(&older, tried), "older than the node's own"),
            (put_up(&offer, another), "built from"),
        ] {
            let refused = refused.unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
    }

    #[test]
    fn the_files_an_operator_accepts_are_those_of_this_computers_platform() {
        let (node, halo) = (BlobId::Sha256([1; 32]), BlobId::Sha256([2; 32]));
        let core = |name: &str| json!({ "platforms": [voted(&node, &halo, name)] });
        assert_eq!(
            named_here(&core(&adopted::platform())),
            Ok(vec![node, halo])
        );
        assert!(
            named_here(&core("elsewhere"))
                .unwrap_err()
                .contains("no core")
        );
    }
}
