//! What compiling left, kept on disk: under a root, one folder per engine named by its fingerprint,
//! and in it, named by the code and the sha256 of the wasm compiled for it, the image with its own
//! digest beside it, or that the compiler refused the code. A note beside them says which wasm the
//! code was rewritten to. An image that is not its digest's is compiled again, never run.
use std::collections::BTreeSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use wasmtime::{Engine, Module};

use crate::compile;

pub(crate) const UNREAD: &str = "unread";
const PART: &str = ".part";
const REFUSED: &str = ".refused";
const REWRITTEN: &str = ".rewritten";
const SUM: &str = ".sum";

static PARTS: AtomicU64 = AtomicU64::new(0);

/// What an engine made of a code: the image a node maps, or the compiler's refusal, which the next
/// asker reads instead of compiling the code to the same end.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Image(PathBuf),
    Refused,
}

impl Kept {
    fn module(&self, engine: &Engine) -> Option<Option<Module>> {
        match self {
            Kept::Image(path) => unsafe { Module::deserialize_file(engine, path) }
                .ok()
                .map(Some),
            Kept::Refused => Some(None),
        }
    }
}

pub(crate) fn engine_name(engine: &Engine) -> String {
    let mut fingerprint = Fingerprint(Sha256::new());
    engine
        .precompile_compatibility_hash()
        .hash(&mut fingerprint);
    hex(&fingerprint.0.finalize())
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Where one engine keeps what it made of one code; `rewriting` names what turns that code into the
/// wasm the engine compiles, so a note another rewriting left is not read.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub root: &'a Path,
    pub engine: &'a str,
    pub rewriting: &'a str,
    pub code: &'a str,
}

impl Place<'_> {
    fn folder(&self) -> PathBuf {
        self.root.join(self.engine)
    }

    fn image_name(&self, digest: &str) -> String {
        format!("{}.{digest}", self.code)
    }

    fn note_name(&self) -> String {
        format!("{}.{}{REWRITTEN}", self.code, self.rewriting)
    }

    pub(crate) fn known(&self) -> Option<Kept> {
        let note = self.folder().join(self.note_name());
        let rewritten = fs::read_to_string(note).ok()?;
        match rewritten == UNREAD {
            true => Some(Kept::Refused),
            false => self.held(&rewritten),
        }
    }

    pub(crate) fn known_module(&self, engine: &Engine) -> Option<Option<Module>> {
        self.known()?.module(engine)
    }

    pub(crate) fn module(&self, engine: &Engine, wasm: &[u8]) -> Option<Module> {
        let rewritten = digest(wasm);
        let read = || self.held(&rewritten)?.module(engine);
        if let Some(kept) = read() {
            self.warn_unkept(self.note(&rewritten));
            return kept;
        }
        let made = compile::image(engine, wasm);
        self.warn_unkept(self.keep(&rewritten, &made));
        let module =
            read().unwrap_or_else(|| unsafe { Module::deserialize(engine, made.ok()?) }.ok());
        compile::give_back();
        module
    }

    pub(crate) fn held(&self, digest: &str) -> Option<Kept> {
        let folder = self.folder();
        let name = self.image_name(digest);
        if folder.join(format!("{name}{REFUSED}")).exists() {
            return Some(Kept::Refused);
        }
        let path = folder.join(&name);
        let image = fs::read(&path).ok()?;
        let sum = fs::read(folder.join(format!("{name}{SUM}"))).ok()?;
        let intact = Sha256::digest(&image)[..] == sum[..];
        intact.then_some(Kept::Image(path))
    }

    pub(crate) fn keep(&self, digest: &str, made: &wasmtime::Result<Vec<u8>>) -> io::Result<()> {
        let folder = self.folder();
        fs::create_dir_all(&folder)?;
        let name = self.image_name(digest);
        match made {
            Ok(image) => {
                let sum = Sha256::digest(image);
                replace(&folder, &format!("{name}{SUM}"), &sum)?;
                replace(&folder, &name, image)?;
            }
            Err(refusal) => {
                let refusal = refusal.to_string();
                replace(&folder, &format!("{name}{REFUSED}"), refusal.as_bytes())?;
            }
        }
        self.note(digest)
    }

    pub(crate) fn note(&self, digest: &str) -> io::Result<()> {
        let folder = self.folder();
        fs::create_dir_all(&folder)?;
        let note = self.note_name();
        replace(&folder, &note, digest.as_bytes())?;
        let name = self.image_name(digest);
        let kept = [
            note,
            format!("{name}{SUM}"),
            format!("{name}{REFUSED}"),
            name,
        ];
        let this_code = format!("{}.", self.code);
        for entry in fs::read_dir(&folder)? {
            let other = entry?.file_name();
            let other = other.to_string_lossy();
            let of_this_code = other.starts_with(&this_code) && !other.ends_with(PART);
            let replaced = of_this_code && !kept.iter().any(|name| *name == other);
            if replaced {
                removed(fs::remove_file(folder.join(&*other)))?;
            }
        }
        Ok(())
    }

    pub(crate) fn warn_unkept(&self, kept: io::Result<()>) {
        if let Err(error) = kept {
            tracing::warn!(target: "ducktape::runtime", event = "module_unkept", root = %self.root.display(), %error, "what this node made of a code could not be kept on disk; the next start makes it again");
        }
    }
}

fn replace(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let part = folder.join(format!(
        "{name}.{}.{}{PART}",
        std::process::id(),
        PARTS.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&part, bytes).and_then(|()| fs::File::open(&part)?.sync_data());
    let placed = written.and_then(|()| fs::rename(&part, folder.join(name)));
    if placed.is_err() {
        let _ = fs::remove_file(&part);
    }
    placed
}

fn listed(folder: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries.collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Each file kept on any engine, with the code it was kept of.
fn files(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for folder in listed(root)? {
        let folder = folder.path();
        if !folder.is_dir() {
            continue;
        }
        for file in listed(&folder)? {
            let name = file.file_name();
            let name = name.to_string_lossy();
            let code = name.split('.').next().unwrap_or_default();
            files.push((code.to_owned(), file.path()));
        }
    }
    Ok(files)
}

pub(crate) fn codes(root: &Path) -> io::Result<BTreeSet<String>> {
    let files = files(root)?.into_iter();
    Ok(files.map(|(code, _)| code).collect())
}

pub(crate) fn remove(root: &Path, codes: &BTreeSet<String>) -> io::Result<()> {
    for (code, file) in files(root)? {
        if codes.contains(&code) {
            removed(fs::remove_file(file))?;
        }
    }
    Ok(())
}

/// Leaves what was kept of `codes` on `engines` and nothing else: what a process is writing now
/// goes too.
pub(crate) fn sweep(
    root: &Path,
    engines: &BTreeSet<&str>,
    codes: &BTreeSet<String>,
) -> io::Result<()> {
    for folder in listed(root)? {
        if !engines.contains(&*folder.file_name().to_string_lossy()) {
            removed(fs::remove_dir_all(folder.path()))?;
        }
    }
    for (code, file) in files(root)? {
        let kept = codes.contains(&code) && !file.to_string_lossy().ends_with(PART);
        if !kept {
            removed(fs::remove_file(file))?;
        }
    }
    Ok(())
}

fn removed(removal: io::Result<()>) -> io::Result<()> {
    match removal {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Fingerprint(Sha256);

impl Hasher for Fingerprint {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    fn finish(&self) -> u64 {
        let digest = self.0.clone().finalize();
        u64::from_le_bytes(digest[..8].try_into().expect("a sha256 is 32 bytes"))
    }
}

#[cfg(test)]
mod tests {
    use wasmtime::Config;

    use super::*;

    const ONE_EMPTY_FUNCTION: [u8; 24] = [
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x02, 0x01, 0x00, 0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b,
    ];
    const REWRITING: &str = "rewriting";

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn kept_name(code: &str) -> String {
        format!("{code}.{}", digest(&ONE_EMPTY_FUNCTION))
    }

    fn kept_names(code: &str) -> Vec<String> {
        vec![
            kept_name(code),
            format!("{}{SUM}", kept_name(code)),
            format!("{code}.{REWRITING}{REWRITTEN}"),
        ]
    }

    fn place<'a>(root: &'a Path, engine: &'a str, code: &'a str) -> Place<'a> {
        Place {
            root,
            engine,
            rewriting: REWRITING,
            code,
        }
    }

    fn load(engine: &Engine, root: &Path, code: &str) -> Option<Module> {
        place(root, &engine_name(engine), code).module(engine, &ONE_EMPTY_FUNCTION)
    }

    #[test]
    fn engines_of_one_config_share_a_name_and_another_config_names_another() {
        let fueled = || {
            let mut config = Config::new();
            config.consume_fuel(true);
            Engine::new(&config).unwrap()
        };
        assert_eq!(engine_name(&fueled()), engine_name(&fueled()));
        assert_ne!(engine_name(&fueled()), engine_name(&Engine::default()));
    }

    #[test]
    fn a_compiled_module_is_kept_once_and_read_back_without_compiling() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        load(&engine, root.path(), "aa").unwrap();
        let folder = root.path().join(engine_name(&engine));
        assert_eq!(names(&folder), kept_names("aa"));
        let kept = folder.join(kept_name("aa"));
        let written = fs::metadata(&kept).unwrap().modified().unwrap();
        let again = load(&engine, root.path(), "aa").unwrap();
        assert!(Engine::same(again.engine(), &engine));
        assert_eq!(fs::metadata(&kept).unwrap().modified().unwrap(), written);
    }

    #[test]
    fn another_rewriting_reads_no_note_of_the_one_before_and_compiles_the_same_wasm_once() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let before = place(root.path(), &name, "aa");
        let after = Place {
            rewriting: "another",
            ..before
        };
        assert_eq!(before.known(), None);
        load(&engine, root.path(), "aa").unwrap();
        let path = root.path().join(&name).join(kept_name("aa"));
        assert_eq!(before.known(), Some(Kept::Image(path.clone())));
        assert_eq!(after.known(), None);
        let written = fs::metadata(&path).unwrap().modified().unwrap();
        after.module(&engine, &ONE_EMPTY_FUNCTION).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), written);
        assert_eq!(after.known(), Some(Kept::Image(path)));
        assert_eq!(before.known(), None);
    }

    #[test]
    fn a_note_whose_image_is_gone_or_that_a_disk_garbled_makes_nothing_known() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let place = place(root.path(), &name, "aa");
        load(&engine, root.path(), "aa").unwrap();
        let note = place.folder().join(place.note_name());
        let good = fs::read(&note).unwrap();
        for garbled in [&good[1..], b"", b"\xff"] {
            fs::write(&note, garbled).unwrap();
            assert_eq!(place.known(), None);
        }
        fs::write(&note, good).unwrap();
        assert!(place.known().is_some());
        fs::remove_file(place.folder().join(kept_name("aa"))).unwrap();
        assert_eq!(place.known(), None);
    }

    #[test]
    fn a_code_no_rewriting_reads_is_known_as_refused() {
        let root = tempfile::tempdir().unwrap();
        let place = place(root.path(), "engine", "aa");
        place.note(UNREAD).unwrap();
        assert_eq!(place.known(), Some(Kept::Refused));
        assert_eq!(names(&place.folder()), [place.note_name()]);
    }

    #[test]
    fn keeping_a_code_replaces_what_its_folder_held_for_that_code_alone() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let folder = root.path().join(engine_name(&engine));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("aa.older"), b"x").unwrap();
        fs::write(folder.join("bb.other"), b"x").unwrap();
        fs::write(folder.join(format!("aa.older.0{PART}")), b"x").unwrap();
        load(&engine, root.path(), "aa").unwrap();
        let mut left = kept_names("aa");
        left.extend([format!("aa.older.0{PART}"), "bb.other".to_owned()]);
        left.sort();
        assert_eq!(names(&folder), left);
    }

    #[test]
    fn a_sweep_keeps_the_named_codes_of_the_named_engines_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        load(&engine, root.path(), "aa").unwrap();
        load(&engine, root.path(), "bb").unwrap();
        let folder = root.path().join(engine_name(&engine));
        fs::write(folder.join(format!("aa.older.0{PART}")), b"x").unwrap();
        fs::create_dir_all(root.path().join("retired")).unwrap();
        let name = engine_name(&engine);
        sweep(
            root.path(),
            &BTreeSet::from([name.as_str()]),
            &BTreeSet::from(["aa".to_owned()]),
        )
        .unwrap();
        assert_eq!(names(root.path()), vec![name]);
        assert_eq!(names(&folder), kept_names("aa"));
    }

    #[test]
    fn removing_a_code_takes_all_of_it_on_every_engine_and_nothing_of_another() {
        let root = tempfile::tempdir().unwrap();
        assert!(codes(root.path()).unwrap().is_empty());
        fs::write(root.path().join("no engine's"), b"x").unwrap();
        let mut left = Vec::new();
        for engine in ["one", "other"] {
            let folder = root.path().join(engine);
            fs::create_dir(&folder).unwrap();
            for kept in ["", SUM, PART] {
                fs::write(folder.join(format!("aa.image{kept}")), b"x").unwrap();
                fs::write(folder.join(format!("bb.image{kept}")), b"x").unwrap();
            }
            left.push(folder);
        }
        let named = |codes: [&str; 2]| BTreeSet::from(codes.map(str::to_owned));
        assert_eq!(codes(root.path()).unwrap(), named(["aa", "bb"]));
        remove(root.path(), &named(["aa", "cc"])).unwrap();
        assert_eq!(
            codes(root.path()).unwrap(),
            BTreeSet::from(["bb".to_owned()])
        );
        for folder in left {
            let whole = ["bb.image", "bb.image.part", "bb.image.sum"];
            assert_eq!(names(&folder), whole);
        }
    }

    #[test]
    fn a_refused_code_is_compiled_once_and_its_refusal_kept_until_the_code_is_swept() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let wasm = b"not a module";
        let place = place(root.path(), &name, "aa");
        assert!(place.module(&engine, wasm).is_none());
        let refusal = format!("aa.{}{REFUSED}", digest(wasm));
        let folder = root.path().join(&name);
        assert_eq!(names(&folder), vec![refusal.clone(), place.note_name()]);
        let written = fs::metadata(folder.join(&refusal))
            .unwrap()
            .modified()
            .unwrap();
        assert!(place.module(&engine, wasm).is_none());
        assert_eq!(place.held(&digest(wasm)), Some(Kept::Refused));
        assert_eq!(place.known(), Some(Kept::Refused));
        let again = fs::metadata(folder.join(&refusal)).unwrap();
        assert_eq!(again.modified().unwrap(), written);
        sweep(
            root.path(),
            &BTreeSet::from([name.as_str()]),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(names(&folder).is_empty());
    }

    #[test]
    fn a_kept_file_that_does_not_read_is_compiled_again_and_replaced() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let folder = root.path().join(engine_name(&engine));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(kept_name("aa"));
        fs::write(&path, b"torn").unwrap();
        load(&engine, root.path(), "aa").unwrap();
        assert_ne!(fs::read(&path).unwrap(), b"torn");
    }

    #[test]
    fn a_kept_file_one_bit_of_which_flipped_is_not_held_and_never_run() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let is_known = || place(root.path(), &name, "aa").known().is_some();
        load(&engine, root.path(), "aa").unwrap();
        let path = root.path().join(&name).join(kept_name("aa"));
        let good = fs::read(&path).unwrap();
        for at in (0..good.len()).step_by(good.len() / 16) {
            let mut bytes = good.clone();
            bytes[at] ^= 1;
            fs::remove_file(&path).unwrap();
            fs::write(&path, bytes).unwrap();
            assert!(!is_known(), "the byte at {at}");
            load(&engine, root.path(), "aa").unwrap();
            assert!(is_known());
            assert_eq!(fs::read(&path).unwrap(), good, "the byte at {at}");
        }
    }

    #[test]
    fn a_folder_that_takes_no_file_still_answers_the_module() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("images");
        fs::write(&root, b"a file where the folder belongs").unwrap();
        load(&Engine::default(), &root, "aa").unwrap();
    }
}
