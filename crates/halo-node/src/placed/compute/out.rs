//! A run's log, outputs and the packs of the commits it made, as 1 MiB chunk blobs (files' chunk
//! size) put in one bundle and held, answered as each files path's chunks for the program that
//! asked the run to commit; a pack lands under the folder the ask names.
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use abi::chain::{Layer, RECENT};
use abi::role::halo::{KeptFile, Output};
use abi::{Outcome, role};
use chain_frame::frame::Frame;
use futures::StreamExt as _;
use node_client::Upload;

use super::backend::blocking;
use super::decide::{self, Unsaid};
use super::{Sentence as _, Talk};

const CHUNK: &str = "chunk";
pub const CHUNK_SIZE: u64 = 1 << 20;

struct Chunked {
    entries: Vec<blob::contract::Entry>,
    uploads: Vec<Upload>,
    changes: Vec<KeptFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packed {
    pub git: PathBuf,
    pub repo: String,
    pub commit: String,
}

pub fn pack_path(packs: &str, repo: &str, commit: &str) -> String {
    format!("{}/{repo}/{commit}.pack", packs.trim_end_matches('/'))
}

pub async fn written(
    talk: &Talk,
    dir: &Path,
    tree: &Path,
    folder: &str,
    packs_at: &str,
    packs: Vec<Packed>,
    with_out: bool,
) -> Result<(Vec<KeptFile>, Vec<String>), Unsaid> {
    let root = dir.to_path_buf();
    let tree = tree.to_path_buf();
    let into = folder.to_owned();
    let at = packs_at.to_owned();
    let gather = move || gathered(&root, &tree, &into, &at, &packs, with_out);
    let (chunked, unpacked) = blocking(gather).await.map_err(Unsaid::Refused)?;
    if !chunked.entries.is_empty() {
        put(talk, chunked.entries, chunked.uploads).await?;
    }
    for made in ["chunks", "packs"] {
        let made = dir.join(made);
        let _ = blocking(move || std::fs::remove_dir_all(made).sentence()).await;
    }
    Ok((chunked.changes, unpacked))
}

fn gathered(
    dir: &Path,
    tree: &Path,
    folder: &str,
    packs_at: &str,
    packs: &[Packed],
    with_out: bool,
) -> Result<(Chunked, Vec<String>), String> {
    let out = tree.join("out");
    let linked = std::fs::symlink_metadata(&out)
        .sentence()?
        .file_type()
        .is_symlink();
    if linked {
        return Err(format!(
            "{} is a symlink, which the machine never follows",
            out.display()
        ));
    }
    let under = |name: &str| format!("{}/{name}", folder.trim_end_matches('/'));
    let mut files = vec![(dir.join("log"), under("log"))];
    let mut names = Vec::new();
    if with_out {
        listed(&out, "", &mut names)?;
    }
    files.extend(names.into_iter().map(|(path, name)| (path, under(&name))));
    let mut unpacked = Vec::new();
    for (index, pack) in packs.iter().enumerate() {
        let into = dir.join("packs").join(format!("{index}.pack"));
        match packed(&pack.git, &pack.commit, &into) {
            Ok(()) => files.push((into, pack_path(packs_at, &pack.repo, &pack.commit))),
            Err(why) => unpacked.push(format!("{} {}: {why}", pack.repo, pack.commit)),
        }
    }
    Ok((chunked(&files, &dir.join("chunks"))?, unpacked))
}

fn git(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.args(["-c", "safe.directory=*"])
        .arg(format!("--git-dir={}", dir.display()))
        .env("GIT_OBJECT_DIRECTORY", dir.join("objects"))
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    git
}

pub fn packed(dir: &Path, commit: &str, into: &Path) -> Result<(), String> {
    let refs = git(dir)
        .args(["for-each-ref", "--format=^%(objectname)", "refs/remotes"])
        .stdin(Stdio::null())
        .output()
        .sentence()?;
    if !refs.status.success() {
        let why = String::from_utf8_lossy(&refs.stderr);
        return Err(format!("its remote refs were not read: {}", why.trim()));
    }
    let mut revs = format!("{commit}\n").into_bytes();
    revs.extend(refs.stdout);
    if let Some(parent) = into.parent() {
        std::fs::create_dir_all(parent).sentence()?;
    }
    let file = File::create(into).sentence()?;
    let mut packing = git(dir)
        .args(["pack-objects", "--revs", "--stdout", "-q"])
        .stdin(Stdio::piped())
        .stdout(file)
        .stderr(Stdio::piped())
        .spawn()
        .sentence()?;
    let mut stdin = packing
        .stdin
        .take()
        .ok_or("git pack-objects took no input")?;
    stdin.write_all(&revs).sentence()?;
    drop(stdin);
    let ran = packing.wait_with_output().sentence()?;
    if !ran.status.success() {
        let why = String::from_utf8_lossy(&ran.stderr);
        return Err(format!("git pack-objects failed: {}", why.trim()));
    }
    Ok(())
}

fn chunked(files: &[(PathBuf, String)], pieces: &Path) -> Result<Chunked, String> {
    let mut chunked = Chunked {
        entries: Vec::new(),
        uploads: Vec::new(),
        changes: Vec::new(),
    };
    for (path, to) in files {
        let metadata = std::fs::metadata(path).sentence()?;
        let size = metadata.len();
        let parts = match size {
            0 => Vec::new(),
            1..=CHUNK_SIZE => vec![path.clone()],
            _ => split(path, size, pieces, chunked.uploads.len())?,
        };
        let mut chunks = Vec::new();
        for part in parts {
            let entry = blob::file_entry(CHUNK, &part).map_err(|refusal| refusal.sentence)?;
            chunks.push(entry.id);
            let fresh = !chunked.entries.iter().any(|held| held.id == entry.id);
            if fresh {
                chunked.entries.push(entry);
                chunked.uploads.push(Upload {
                    kind: CHUNK.to_owned(),
                    path: part,
                });
            }
        }
        chunked.changes.push(KeptFile {
            path: to.clone(),
            size,
            chunks,
            exec: executable_by_its_owner(&metadata),
        });
    }
    Ok(chunked)
}

fn executable_by_its_owner(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o100 != 0
}

pub async fn outputs(talk: &Talk, dir: &Path, kind: &str) -> Result<Vec<Output>, Unsaid> {
    let out = dir.join("out");
    let kind = kind.to_owned();
    let (entries, uploads, named) = blocking(move || put_as(&out, &kind))
        .await
        .map_err(Unsaid::Refused)?;
    if !entries.is_empty() {
        put(talk, entries, uploads).await?;
    }
    Ok(named)
}

type PutAs = (Vec<blob::contract::Entry>, Vec<Upload>, Vec<Output>);

fn put_as(out: &Path, kind: &str) -> Result<PutAs, String> {
    let mut files = Vec::new();
    listed(out, "", &mut files)?;
    let mut entries: Vec<blob::contract::Entry> = Vec::new();
    let mut uploads = Vec::new();
    let mut named = Vec::new();
    for (path, name) in files {
        let entry = blob::file_entry(kind, &path).map_err(|refusal| refusal.sentence)?;
        let under = name.strip_prefix("out/").unwrap_or(&name).to_owned();
        let size = std::fs::metadata(&path).sentence()?.len();
        named.push(Output {
            path: under,
            blob: entry.id,
            size,
        });
        if !entries.iter().any(|held| held.id == entry.id) {
            entries.push(entry);
            uploads.push(Upload {
                kind: kind.to_owned(),
                path,
            });
        }
    }
    Ok((entries, uploads, named))
}

fn split(path: &Path, size: u64, pieces: &Path, first: usize) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(pieces).sentence()?;
    let mut file = File::open(path).sentence()?;
    let mut parts = Vec::new();
    for index in 0..size.div_ceil(CHUNK_SIZE) {
        let mut bytes = Vec::new();
        (&mut file)
            .take(CHUNK_SIZE)
            .read_to_end(&mut bytes)
            .sentence()?;
        let piece = pieces.join(format!("{first}-{index}"));
        std::fs::write(&piece, &bytes).sentence()?;
        parts.push(piece);
    }
    Ok(parts)
}

fn listed(dir: &Path, under: &str, files: &mut Vec<(PathBuf, String)>) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .sentence()?
        .collect::<Result<_, _>>()
        .sentence()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = format!("{under}{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().sentence()?;
        if kind.is_dir() {
            listed(&entry.path(), &format!("{name}/"), files)?;
            continue;
        }
        if kind.is_file() {
            files.push((entry.path(), format!("out/{name}")));
        }
    }
    Ok(())
}

pub async fn put_bytes(
    talk: &Talk,
    dir: &Path,
    items: Vec<(String, Vec<u8>)>,
) -> Result<(Option<u64>, Vec<abi::BlobId>), Unsaid> {
    let dir = dir.to_path_buf();
    let (entries, uploads, ids) = blocking(move || written_items(&dir, items))
        .await
        .map_err(Unsaid::Refused)?;
    let paths: Vec<PathBuf> = uploads.iter().map(|upload| upload.path.clone()).collect();
    let put = match entries.is_empty() {
        true => Ok(None),
        false => put(talk, entries, uploads).await.map(Some),
    };
    let _ = blocking(move || {
        paths
            .iter()
            .for_each(|path| drop(std::fs::remove_file(path)));
        Ok(())
    })
    .await;
    put.map(|bundle| (bundle, ids))
}

type Written = (Vec<blob::contract::Entry>, Vec<Upload>, Vec<abi::BlobId>);

fn written_items(dir: &Path, items: Vec<(String, Vec<u8>)>) -> Result<Written, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(dir).sentence()?;
    let mut entries: Vec<blob::contract::Entry> = Vec::new();
    let mut uploads = Vec::new();
    let mut ids = Vec::new();
    for (kind, bytes) in items {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{}.{n}", std::process::id()));
        std::fs::write(&path, &bytes).sentence()?;
        let entry = blob::file_entry(&kind, &path).map_err(|refusal| refusal.sentence)?;
        ids.push(entry.id);
        match entries.iter().any(|held| held.id == entry.id) {
            true => std::fs::remove_file(&path).sentence()?,
            false => {
                entries.push(entry);
                uploads.push(Upload { kind, path });
            }
        }
    }
    Ok((entries, uploads, ids))
}

pub async fn put(
    talk: &Talk,
    entries: Vec<blob::contract::Entry>,
    uploads: Vec<Upload>,
) -> Result<u64, Unsaid> {
    let status = talk.client.status().await.map_err(Unsaid::of)?;
    let program = status
        .roles
        .bound(role::BLOBS)
        .map_err(|refusal| Unsaid::Refused(refusal.sentence))?;
    let put = blob::contract::Op::Put { blobs: entries };
    let frame = Frame::sign(
        &talk.key,
        status.network.as_bytes(),
        status.anchor(),
        None,
        program,
        abi::encode(&put),
    );
    let mut blocks = talk.client.changes(RECENT).await.map_err(Unsaid::of)?;
    let landed = talk.client.land_blobs(&frame, uploads).await;
    let (put_at, receipt) = landed.map_err(Unsaid::of)?;
    let bundle: u64 = match receipt.outcome {
        Outcome::Applied { output } => {
            abi::decode(&output).map_err(|refusal| Unsaid::Refused(refusal.sentence))?
        }
        Outcome::Rejected(refusal) => {
            return Err(Unsaid::Refused(format!(
                "the chunks were refused: {}: {}",
                refusal.reason, refusal.sentence
            )));
        }
    };
    let mut height = put_at;
    loop {
        let held = held(talk, bundle).await?;
        if let Some(kept) = decide::custody(bundle, held, height, put_at) {
            return kept.map(|()| bundle).map_err(Unsaid::Refused);
        }
        height = match blocks.next().await {
            Some(Ok(change)) => change.height,
            Some(Err(error)) => return Err(Unsaid::of(error)),
            None => {
                return Err(Unsaid::Unreached(format!(
                    "the node closed its block stream before bundle {bundle} was held"
                )));
            }
        };
    }
}

async fn held(talk: &Talk, bundle: u64) -> Result<bool, Unsaid> {
    let status = talk.client.status().await.map_err(Unsaid::of)?;
    let program = status
        .roles
        .bound(role::BLOBS)
        .map_err(|refusal| Unsaid::Refused(refusal.sentence))?
        .to_owned();
    let asked = blob::contract::Query::Bundle { n: bundle };
    let answer = (talk.client)
        .ask(Layer::Confirmed, &program, abi::encode(&asked))
        .await
        .map_err(Unsaid::of)?;
    let reply = abi::decode::<blob::contract::Reply>(&answer);
    let why = "blobs answered Bundle with a Held reply";
    match reply.map_err(|refusal| Unsaid::Refused(refusal.sentence))? {
        blob::contract::Reply::Bundle(found) => Ok(found.is_some_and(|found| found.held())),
        blob::contract::Reply::Held(_) => Err(Unsaid::Refused(why.into())),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const PACKS_AT: &str = "/shared/compute/packs";

    #[test]
    fn bytes_are_written_once_per_blob_and_answered_in_order() {
        let root = tempfile::tempdir().unwrap();
        let items = vec![
            ("chunk".to_owned(), b"a".to_vec()),
            ("chunk".to_owned(), b"b".to_vec()),
            ("chunk".to_owned(), b"a".to_vec()),
        ];
        let (entries, uploads, ids) = written_items(root.path(), items).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(uploads.len(), 2);
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], ids[2]);
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[1], entries[1].id);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn outputs_are_listed_under_out_in_path_order_beside_the_log() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir_all(out.join("b")).unwrap();
        std::fs::write(out.join("z"), "z").unwrap();
        std::fs::write(out.join("b/a"), "a").unwrap();
        let mut files = Vec::new();
        listed(&out, "", &mut files).unwrap();
        let names: Vec<&str> = files.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(names, ["out/b/a", "out/z"]);
    }

    #[test]
    fn a_small_file_is_its_own_chunk_a_large_one_is_cut_and_an_empty_one_has_none() {
        let root = tempfile::tempdir().unwrap();
        let small = root.path().join("small");
        let large = root.path().join("large");
        let empty = root.path().join("empty");
        std::fs::write(&small, "hi").unwrap();
        std::fs::write(&large, vec![7u8; (CHUNK_SIZE + 1) as usize]).unwrap();
        std::fs::write(&empty, "").unwrap();
        let files = [
            (small.clone(), "/shared/fleet/1/log".to_owned()),
            (large, "/shared/fleet/1/out/large".to_owned()),
            (empty, "/shared/fleet/1/out/empty".to_owned()),
        ];
        let pieces = root.path().join("chunks");
        let made = chunked(&files, &pieces).unwrap();
        assert_eq!(made.uploads.len(), 3);
        assert_eq!(made.uploads[0].path, small);
        let counts: Vec<usize> = made
            .changes
            .iter()
            .map(|change| change.chunks.len())
            .collect();
        assert_eq!(counts, [1, 2, 0]);
        assert_eq!(made.changes[1].path, "/shared/fleet/1/out/large");
    }

    #[cfg(unix)]
    #[test]
    fn an_out_that_is_a_symlink_is_refused_and_never_followed() {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("log"), "").unwrap();
        std::os::unix::fs::symlink(root.path(), run.join("out")).unwrap();
        let refused = gathered(&run, &run, "/shared/c/1/", PACKS_AT, &[], true)
            .err()
            .unwrap();
        assert!(refused.contains("symlink"), "{refused}");
    }

    #[test]
    fn a_kept_file_is_executable_where_the_run_left_its_owner_the_exec_bit() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(run.join("out")).unwrap();
        std::fs::write(run.join("log"), "l").unwrap();
        let moded = |name: &str, mode| {
            std::fs::write(run.join(name), name).unwrap();
            std::fs::set_permissions(run.join(name), std::fs::Permissions::from_mode(mode))
                .unwrap();
        };
        moded("out/notes", 0o644);
        moded("out/others.sh", 0o611);
        moded("out/run.sh", 0o755);
        moded("out/yours.sh", 0o700);
        let (chunked, _) = gathered(&run, &run, "/shared/c/1/", PACKS_AT, &[], true).unwrap();
        let modes: Vec<(&str, bool)> = (chunked.changes.iter())
            .map(|file| (file.path.as_str(), file.exec))
            .collect();
        let expected = [
            ("/shared/c/1/log", false),
            ("/shared/c/1/out/notes", false),
            ("/shared/c/1/out/others.sh", false),
            ("/shared/c/1/out/run.sh", true),
            ("/shared/c/1/out/yours.sh", true),
        ];
        assert_eq!(modes, expected);
    }

    #[test]
    fn an_output_put_as_a_kind_is_named_by_the_id_of_its_bytes_framed_as_that_kind() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("harness.wasm"), "\0asm").unwrap();
        let (entries, uploads, named) = put_as(&out, "program").unwrap();
        let framed = blob::frame("program", b"\0asm").unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, id);
        assert_eq!(entries[0].len, framed.len() as u64);
        assert_eq!(entries[0].kind, "program");
        assert_eq!(uploads[0].kind, "program");
        let said = Output {
            path: "harness.wasm".into(),
            blob: id,
            size: 4,
        };
        assert_eq!(named, [said]);
    }

    #[test]
    fn a_run_whose_outputs_are_blobs_keeps_only_its_log_in_files() {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(run.join("out")).unwrap();
        std::fs::write(run.join("log"), "l").unwrap();
        std::fs::write(run.join("out/a"), "a").unwrap();
        let paths = |with_out| {
            let (chunked, _) =
                gathered(&run, &run, "/shared/c/1/", PACKS_AT, &[], with_out).unwrap();
            let puts = chunked.changes.iter().map(|change| change.path.clone());
            puts.collect::<Vec<_>>()
        };
        assert_eq!(paths(true), ["/shared/c/1/log", "/shared/c/1/out/a"]);
        assert_eq!(paths(false), ["/shared/c/1/log"]);
    }

    pub fn git_in(dir: &Path, args: &[&str]) -> String {
        let ran = Command::new("git")
            .args([
                "-c",
                "user.name=machine",
                "-c",
                "user.email=machine@compute",
                "-c",
                "init.defaultBranch=main",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8(ran.stdout).unwrap().trim().to_owned()
    }

    pub fn made_commit(root: &Path) -> (PathBuf, PathBuf, String) {
        let origin = root.join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "--quiet"]);
        std::fs::write(origin.join("a"), "a").unwrap();
        git_in(&origin, &["add", "a"]);
        git_in(&origin, &["commit", "--quiet", "-m", "a"]);
        let made = root.join("made");
        git_in(root, &["clone", "--quiet", "origin", "made"]);
        std::fs::write(made.join("b"), "b").unwrap();
        git_in(&made, &["add", "b"]);
        git_in(&made, &["commit", "--quiet", "-m", "b"]);
        let commit = git_in(&made, &["rev-parse", "HEAD"]);
        (origin, made, commit)
    }

    #[test]
    fn a_runs_commit_packs_beside_its_outputs_at_its_pack_path_and_a_bad_one_is_named() {
        let root = tempfile::tempdir().unwrap();
        let (_, made, commit) = made_commit(root.path());
        let run = root.path().join("run");
        std::fs::create_dir_all(run.join("out")).unwrap();
        std::fs::write(run.join("log"), "ran").unwrap();
        let packs = [
            Packed {
                git: made.join(".git"),
                repo: "core".into(),
                commit: commit.clone(),
            },
            Packed {
                git: root.path().join("nowhere"),
                repo: "app".into(),
                commit: "ab".repeat(20),
            },
        ];
        let (chunked, unpacked) =
            gathered(&run, &run, "/shared/fleet/3/", PACKS_AT, &packs, true).unwrap();
        let paths: Vec<&str> = chunked
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        let pack = pack_path(PACKS_AT, "core", &commit);
        assert_eq!(paths, ["/shared/fleet/3/log", pack.as_str()]);
        assert_eq!(unpacked.len(), 1);
        assert!(unpacked[0].starts_with("app "), "{unpacked:?}");
    }
}
