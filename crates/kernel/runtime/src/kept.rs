//! What compiling left, kept on disk: under a root, one folder per engine named by its fingerprint,
//! and in it each code's image or refusal, with a note of the wasm it was compiled from and of the
//! native stack its runs need. What is not its own digest's is made again, never read.
use std::collections::BTreeSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use wasmtime::{Engine, Module};

use crate::{Measured, Source};

pub(crate) const UNREAD: &str = "unread";
const PART: &str = ".part";
const INVALID: &str = ".invalid";
const UNMADE: &str = ".unmade";
const REWRITTEN: &str = ".rewritten";
const SUM: &str = ".sum";

static PARTS: AtomicU64 = AtomicU64::new(0);

/// Why an engine has no module of a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The code is no wasm the network runs, which every computer finds alike.
    Invalid,
    /// It is, and this computer does not make a module of it. Another may.
    Unmade,
}

impl Refused {
    fn of(engine: &Engine, wasm: &[u8]) -> Refused {
        match Module::validate(engine, wasm) {
            Ok(()) => Refused::Unmade,
            Err(_) => Refused::Invalid,
        }
    }

    fn mark(self) -> &'static str {
        match self {
            Refused::Invalid => INVALID,
            Refused::Unmade => UNMADE,
        }
    }
}

/// What an engine made of a code: the image a node maps, or why there is none, which the next
/// asker reads instead of compiling the code to the same end.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Image(PathBuf),
    Refused(Refused),
}

impl Kept {
    fn module(&self, engine: &Engine) -> Option<Result<Module, Refused>> {
        match self {
            Kept::Image(path) => unsafe { Module::deserialize_file(engine, path) }
                .ok()
                .map(Ok),
            Kept::Refused(refused) => Some(Err(*refused)),
        }
    }
}

/// What a note says is kept of a code, and the native stack its runs need.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) kept: Kept,
    pub(crate) stack: usize,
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

    pub(crate) fn known(&self) -> Option<Known> {
        let note = self.folder().join(self.note_name());
        let note = fs::read_to_string(note).ok()?;
        let (said, sum) = note.rsplit_once(' ')?;
        let intact = digest(said.as_bytes()) == sum;
        if !intact {
            return None;
        }
        let (rewritten, stack) = said.split_once(' ')?;
        let kept = match rewritten == UNREAD {
            true => Kept::Refused(Refused::Invalid),
            false => self.held(rewritten)?,
        };
        let stack = stack.parse().ok()?;
        Some(Known { kept, stack })
    }

    pub(crate) fn known_module(&self, engine: &Engine) -> Option<Result<Measured, Refused>> {
        let Known { kept, stack } = self.known()?;
        let module = kept.module(engine)?;
        Some(module.map(|module| Measured { module, stack }))
    }

    pub(crate) fn made(
        &self,
        engine: &Engine,
        source: &Source<'_>,
        compile: impl FnOnce(&Engine, &[u8]) -> wasmtime::Result<Vec<u8>>,
    ) -> (Result<Measured, Refused>, io::Result<()>) {
        let rewritten = digest(&source.wasm);
        let read = || self.held(&rewritten)?.module(engine);
        let (module, kept) = match read() {
            Some(module) => (module, Ok(())),
            None => {
                let made = compile(engine, &source.wasm)
                    .map_err(|error| (Refused::of(engine, &source.wasm), error));
                let kept = self.keep(&rewritten, &made);
                let unkept = || {
                    let image = made.map_err(|(refused, _)| refused)?;
                    unsafe { Module::deserialize(engine, image) }.map_err(|_| Refused::Unmade)
                };
                (read().unwrap_or_else(unkept), kept)
            }
        };
        let made = module.map(|module| source.measured(module));
        let stack = made.as_ref().map_or(0, |made| made.stack);
        let noted = kept.and_then(|()| self.note(&rewritten, stack));
        (made, noted)
    }

    pub(crate) fn held(&self, digest: &str) -> Option<Kept> {
        let folder = self.folder();
        let name = self.image_name(digest);
        for refused in [Refused::Invalid, Refused::Unmade] {
            if folder.join(format!("{name}{}", refused.mark())).exists() {
                return Some(Kept::Refused(refused));
            }
        }
        let path = folder.join(&name);
        let sum = fs::read(folder.join(format!("{name}{SUM}"))).ok()?;
        let intact = sum_of(&path).ok()? == sum[..];
        intact.then_some(Kept::Image(path))
    }

    fn keep(
        &self,
        digest: &str,
        made: &Result<Vec<u8>, (Refused, wasmtime::Error)>,
    ) -> io::Result<()> {
        let folder = self.folder();
        fs::create_dir_all(&folder)?;
        let name = self.image_name(digest);
        match made {
            Ok(image) => {
                let sum = Sha256::digest(image);
                replace(&folder, &format!("{name}{SUM}"), &sum)?;
                replace(&folder, &name, image)?;
            }
            Err((refused, error)) => {
                let mark = format!("{name}{}", refused.mark());
                replace(&folder, &mark, error.to_string().as_bytes())?;
            }
        }
        Ok(())
    }

    pub(crate) fn note(&self, rewritten: &str, stack: usize) -> io::Result<()> {
        let folder = self.folder();
        fs::create_dir_all(&folder)?;
        let note = self.note_name();
        let said = format!("{rewritten} {stack}");
        let sum = digest(said.as_bytes());
        replace(&folder, &note, format!("{said} {sum}").as_bytes())?;
        let name = self.image_name(rewritten);
        let kept = [
            note,
            format!("{name}{SUM}"),
            format!("{name}{INVALID}"),
            format!("{name}{UNMADE}"),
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

/// An image is as large as its program's code made it, so hashing one is long computing.
fn sum_of(path: &Path) -> io::Result<[u8; 32]> {
    disk::cpus::computing(|| {
        let mut sum = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut sum)?;
        Ok(sum.finalize().into())
    })
}

fn replace(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let part = folder.join(format!(
        "{name}.{}.{}{PART}",
        std::process::id(),
        PARTS.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&part, bytes).and_then(|()| disk::sync_data(&fs::File::open(&part)?));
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
    use crate::compile;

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

    fn source(wasm: &[u8]) -> Source<'_> {
        Source {
            wasm: wasm.into(),
            charges: None,
        }
    }

    fn made(place: &Place<'_>, engine: &Engine, wasm: &[u8]) -> Result<Module, Refused> {
        let (made, _) = place.made(engine, &source(wasm), compile::image);
        made.map(|made| made.module)
    }

    fn load(engine: &Engine, root: &Path, code: &str) -> Result<Module, Refused> {
        made(
            &place(root, &engine_name(engine), code),
            engine,
            &ONE_EMPTY_FUNCTION,
        )
    }

    fn known(place: &Place<'_>) -> Option<Kept> {
        place.known().map(|known| known.kept)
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
        assert_eq!(known(&before), Some(Kept::Image(path.clone())));
        assert_eq!(after.known(), None);
        let written = fs::metadata(&path).unwrap().modified().unwrap();
        made(&after, &engine, &ONE_EMPTY_FUNCTION).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), written);
        assert_eq!(known(&after), Some(Kept::Image(path)));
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
    fn a_note_keeps_the_stack_a_codes_runs_need_and_one_with_another_digit_is_not_read() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let place = place(root.path(), &name, "aa");
        load(&engine, root.path(), "aa").unwrap();
        place.note(&digest(&ONE_EMPTY_FUNCTION), 1234).unwrap();
        assert_eq!(place.known().unwrap().stack, 1234);
        let note = place.folder().join(place.note_name());
        let said = fs::read_to_string(&note).unwrap();
        fs::write(&note, said.replace(" 1234 ", " 1235 ")).unwrap();
        assert_eq!(place.known(), None);
    }

    #[test]
    fn a_code_no_rewriting_reads_is_known_as_refused() {
        let root = tempfile::tempdir().unwrap();
        let place = place(root.path(), "engine", "aa");
        place.note(UNREAD, 0).unwrap();
        assert_eq!(known(&place), Some(Kept::Refused(Refused::Invalid)));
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
        assert_eq!(made(&place, &engine, wasm).err(), Some(Refused::Invalid));
        let refusal = format!("aa.{}{INVALID}", digest(wasm));
        let folder = root.path().join(&name);
        assert_eq!(names(&folder), vec![refusal.clone(), place.note_name()]);
        let written = fs::metadata(folder.join(&refusal))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(made(&place, &engine, wasm).err(), Some(Refused::Invalid));
        let refused = || Some(Kept::Refused(Refused::Invalid));
        assert_eq!(place.held(&digest(wasm)), refused());
        assert_eq!(known(&place), refused());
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
    fn a_wasm_this_compiler_does_not_make_is_told_from_one_no_node_runs() {
        let gives_up = |_: &Engine, _: &[u8]| Err(wasmtime::Error::msg("past the compiler"));
        let engine = Engine::default();
        let name = engine_name(&engine);
        for (wasm, refused) in [
            (&ONE_EMPTY_FUNCTION[..], Refused::Unmade),
            (b"not a module", Refused::Invalid),
        ] {
            let root = tempfile::tempdir().unwrap();
            let place = place(root.path(), &name, "aa");
            let (made, kept) = place.made(&engine, &source(wasm), gives_up);
            kept.unwrap();
            assert_eq!(made.err(), Some(refused));
            assert_eq!(known(&place), Some(Kept::Refused(refused)));
            let again = place.known_module(&engine).unwrap();
            assert_eq!(again.err(), Some(refused));
        }
    }

    #[test]
    fn a_refusal_an_earlier_release_kept_says_not_whose_it_is_and_is_judged_again() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let place = place(root.path(), &name, "aa");
        let refusal = format!("{}.refused", kept_name("aa"));
        fs::create_dir_all(place.folder()).unwrap();
        fs::write(place.folder().join(refusal), b"x").unwrap();
        place.note(&digest(&ONE_EMPTY_FUNCTION), 0).unwrap();
        assert_eq!(place.known(), None);
        load(&engine, root.path(), "aa").unwrap();
        assert_eq!(names(&place.folder()), kept_names("aa"));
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
