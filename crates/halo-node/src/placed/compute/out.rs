//! A run's log and the files of the folders it keeps, as 1 MiB chunk blobs (files' chunk size) put
//! in one bundle and held, each answered by its path in the run's tree; or each file of a folder
//! kept as blobs put as one blob of its kind.
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use abi::chain::{Layer, RECENT};
use abi::role::halo::{Keep, KeptAs, KeptFile, Output};
use abi::{Outcome, role};
use chain_frame::frame::{Frame, Signing as _};
use futures::StreamExt as _;
use node_client::Upload;

use super::backend::{self, blocking};
use super::decide::{self, Unsaid};
use super::{Sentence as _, Talk};

const CHUNK: &str = "chunk";
pub const CHUNK_SIZE: u64 = 1 << 20;

struct Chunked {
    entries: Vec<blob::contract::Entry>,
    uploads: Vec<Upload>,
    changes: Vec<KeptFile>,
}

pub async fn written(
    talk: &Talk,
    dir: &Path,
    tree: &Path,
    keeps: &[Keep],
) -> Result<Vec<KeptFile>, Unsaid> {
    let root = dir.to_path_buf();
    let tree = tree.to_path_buf();
    let keeps = keeps.to_vec();
    let gather = move || gathered(&root, &tree, &keeps);
    let chunked = blocking(gather).await.map_err(Unsaid::Refused)?;
    if !chunked.entries.is_empty() {
        put(talk, chunked.entries, chunked.uploads).await?;
    }
    let made = dir.join("chunks");
    let _ = blocking(move || std::fs::remove_dir_all(made).sentence()).await;
    Ok(chunked.changes)
}

fn kept_folder(tree: &Path, folder: &str) -> Result<(PathBuf, String), String> {
    let at = backend::in_tree(tree, folder)?;
    let named = backend::inside(Path::new(""), folder)?;
    Ok((at, format!("{}/", named.to_string_lossy())))
}

fn gathered(dir: &Path, tree: &Path, keeps: &[Keep]) -> Result<Chunked, String> {
    let mut files = vec![(dir.join("log"), "log".to_owned())];
    for keep in keeps.iter().filter(|keep| keep.kept == KeptAs::Files) {
        let (at, under) = kept_folder(tree, &keep.folder)?;
        listed(&at, &under, &mut files)?;
    }
    chunked(&files, &dir.join("chunks"))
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

pub async fn outputs(talk: &Talk, tree: &Path, keeps: &[Keep]) -> Result<Vec<Output>, Unsaid> {
    let tree = tree.to_path_buf();
    let keeps = keeps.to_vec();
    let (entries, uploads, named) = blocking(move || put_all(&tree, &keeps))
        .await
        .map_err(Unsaid::Refused)?;
    if !entries.is_empty() {
        put(talk, entries, uploads).await?;
    }
    Ok(named)
}

type PutAs = (Vec<blob::contract::Entry>, Vec<Upload>, Vec<Output>);

fn put_all(tree: &Path, keeps: &[Keep]) -> Result<PutAs, String> {
    let mut all: PutAs = (Vec::new(), Vec::new(), Vec::new());
    for keep in keeps {
        let KeptAs::Blobs { kind } = &keep.kept else {
            continue;
        };
        let (at, under) = kept_folder(tree, &keep.folder)?;
        put_as(&at, &under, kind, &mut all)?;
    }
    Ok(all)
}

fn put_as(folder: &Path, under: &str, kind: &str, all: &mut PutAs) -> Result<(), String> {
    let (entries, uploads, named) = all;
    let mut files = Vec::new();
    listed(folder, under, &mut files)?;
    for (path, name) in files {
        let entry = blob::file_entry(kind, &path).map_err(|refusal| refusal.sentence)?;
        let size = std::fs::metadata(&path).sentence()?.len();
        named.push(Output {
            path: name,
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
    Ok(())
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
            files.push((entry.path(), name));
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

    fn kept(folder: &str, kept: KeptAs) -> Keep {
        Keep {
            folder: folder.into(),
            kept,
        }
    }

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
        listed(&out, "out/", &mut files).unwrap();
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
        let refused = gathered(&run, &run, &[kept("out", KeptAs::Files)])
            .err()
            .unwrap();
        assert!(refused.contains("symlink"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_folder_reached_through_a_symlink_the_run_planted_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("host");
        std::fs::create_dir_all(host.join("out")).unwrap();
        std::fs::write(host.join("out").join("secret"), "s").unwrap();
        let run = root.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("log"), "").unwrap();
        std::os::unix::fs::symlink(&host, run.join("a")).unwrap();
        let refused = gathered(&run, &run, &[kept("a/out", KeptAs::Files)])
            .err()
            .unwrap();
        assert!(refused.contains("symlink"), "{refused}");
        let blobs = KeptAs::Blobs {
            kind: "output".into(),
        };
        assert!(put_all(&run, &[kept("a/out", blobs)]).is_err());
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
        let chunked = gathered(&run, &run, &[kept("out", KeptAs::Files)]).unwrap();
        let modes: Vec<(&str, bool)> = (chunked.changes.iter())
            .map(|file| (file.path.as_str(), file.exec))
            .collect();
        let expected = [
            ("log", false),
            ("out/notes", false),
            ("out/others.sh", false),
            ("out/run.sh", true),
            ("out/yours.sh", true),
        ];
        assert_eq!(modes, expected);
    }

    #[test]
    fn an_output_put_as_a_kind_is_named_by_the_id_of_its_bytes_framed_as_that_kind() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("harness.wasm"), "\0asm").unwrap();
        let (entries, uploads, named) = put_all(
            root.path(),
            &[kept(
                "/out/",
                KeptAs::Blobs {
                    kind: "program".into(),
                },
            )],
        )
        .unwrap();
        let framed = blob::frame("program", b"\0asm").unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, id);
        assert_eq!(entries[0].len, framed.len() as u64);
        assert_eq!(entries[0].kind, "program");
        assert_eq!(uploads[0].kind, "program");
        let said = Output {
            path: "out/harness.wasm".into(),
            blob: id,
            size: 4,
        };
        assert_eq!(named, [said]);
    }

    #[test]
    fn a_run_keeps_its_log_and_each_folder_it_keeps_as_files_and_no_other() {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        for folder in ["out", "packs/core", "work"] {
            std::fs::create_dir_all(run.join(folder)).unwrap();
        }
        std::fs::write(run.join("log"), "l").unwrap();
        std::fs::write(run.join("out/a"), "a").unwrap();
        std::fs::write(run.join("packs/core/c.pack"), "p").unwrap();
        std::fs::write(run.join("work/w"), "w").unwrap();
        let paths = |keeps: &[Keep]| {
            let chunked = gathered(&run, &run, keeps).unwrap();
            let puts = chunked.changes.iter().map(|change| change.path.clone());
            puts.collect::<Vec<_>>()
        };
        let files = [kept("out", KeptAs::Files), kept("packs", KeptAs::Files)];
        assert_eq!(paths(&files), ["log", "out/a", "packs/core/c.pack"]);
        let blobs = [kept(
            "out",
            KeptAs::Blobs {
                kind: "program".into(),
            },
        )];
        assert_eq!(paths(&blobs), ["log"]);
        assert!(gathered(&run, &run, &[kept("../x", KeptAs::Files)]).is_err());
    }
}
