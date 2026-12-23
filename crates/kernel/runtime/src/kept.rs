//! What compiling left, kept on disk: under a root, one folder per engine named by its fingerprint,
//! and in it, named by the code and the sha256 of the wasm compiled for it, the image with its own
//! digest beside it, or that the compiler refused the code. An image that is not its digest's is
//! compiled again, never run.
use std::collections::BTreeSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use wasmtime::{Engine, Module};

use crate::compile;

const PART: &str = ".part";
const REFUSED: &str = ".refused";
const SUM: &str = ".sum";

static PARTS: AtomicU64 = AtomicU64::new(0);

/// What an engine made of a code: the image a node maps, or the compiler's refusal, which the next
/// asker reads instead of compiling the code to the same end.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Image(PathBuf),
    Refused,
}

pub(crate) fn engine_name(engine: &Engine) -> String {
    let mut fingerprint = Fingerprint(Sha256::new());
    engine
        .precompile_compatibility_hash()
        .hash(&mut fingerprint);
    hex(&fingerprint.0.finalize())
}

pub(crate) fn module(
    engine: &Engine,
    engine_name: &str,
    wasm: &[u8],
    root: &Path,
    code: &str,
) -> Option<Module> {
    let read = || match held(engine_name, wasm, root, code)? {
        Kept::Image(path) => unsafe { Module::deserialize_file(engine, &path) }
            .ok()
            .map(Some),
        Kept::Refused => Some(None),
    };
    if let Some(kept) = read() {
        return kept;
    }
    let made = compile::image(engine, wasm);
    if let Err(error) = keep(engine_name, wasm, root, code, &made) {
        tracing::warn!(target: "ducktape::runtime", event = "module_unkept", root = %root.display(), %error, "what compiling a module left could not be kept on disk; the module runs from memory and the next start compiles it again");
    }
    read().unwrap_or_else(|| unsafe { Module::deserialize(engine, made.ok()?) }.ok())
}

fn image_name(wasm: &[u8], code: &str) -> String {
    format!("{code}.{}", hex(&Sha256::digest(wasm)))
}

pub(crate) fn held(engine_name: &str, wasm: &[u8], root: &Path, code: &str) -> Option<Kept> {
    let folder = root.join(engine_name);
    let name = image_name(wasm, code);
    if folder.join(format!("{name}{REFUSED}")).exists() {
        return Some(Kept::Refused);
    }
    let path = folder.join(&name);
    let image = fs::read(&path).ok()?;
    let sum = fs::read(folder.join(format!("{name}{SUM}"))).ok()?;
    let intact = Sha256::digest(&image)[..] == sum[..];
    intact.then_some(Kept::Image(path))
}

pub(crate) fn keep(
    engine_name: &str,
    wasm: &[u8],
    root: &Path,
    code: &str,
    made: &wasmtime::Result<Vec<u8>>,
) -> io::Result<()> {
    let folder = root.join(engine_name);
    fs::create_dir_all(&folder)?;
    let name = image_name(wasm, code);
    let kept = match made {
        Ok(image) => {
            let sum = format!("{name}{SUM}");
            replace(&folder, &sum, &Sha256::digest(image))?;
            replace(&folder, &name, image)?;
            vec![sum, name]
        }
        Err(refusal) => {
            let refused = format!("{name}{REFUSED}");
            replace(&folder, &refused, refusal.to_string().as_bytes())?;
            vec![refused]
        }
    };
    let older = format!("{code}.");
    for entry in fs::read_dir(&folder)? {
        let other = entry?.file_name();
        let other = other.to_string_lossy();
        let of_this_code = other.starts_with(&older) && !other.ends_with(PART);
        let replaced = of_this_code && !kept.iter().any(|name| *name == other);
        if replaced {
            removed(fs::remove_file(folder.join(&*other)))?;
        }
    }
    Ok(())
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

pub(crate) fn sweep(
    root: &Path,
    engines: &BTreeSet<&str>,
    codes: &BTreeSet<String>,
) -> io::Result<()> {
    let folders = match fs::read_dir(root) {
        Ok(folders) => folders,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for folder in folders {
        let folder = folder?;
        let engine = folder.file_name();
        if !engines.contains(&*engine.to_string_lossy()) {
            removed(fs::remove_dir_all(folder.path()))?;
            continue;
        }
        for file in fs::read_dir(folder.path())? {
            let file = file?;
            let name = file.file_name();
            let name = name.to_string_lossy();
            let code = name.split('.').next().unwrap_or_default();
            let kept = codes.contains(code) && !name.ends_with(PART);
            if !kept {
                removed(fs::remove_file(file.path()))?;
            }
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

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn kept_name(code: &str) -> String {
        format!("{code}.{}", hex(&Sha256::digest(ONE_EMPTY_FUNCTION)))
    }

    fn kept_names(code: &str) -> Vec<String> {
        vec![kept_name(code), format!("{}{SUM}", kept_name(code))]
    }

    fn load(engine: &Engine, root: &Path, code: &str) -> Option<Module> {
        module(
            engine,
            &engine_name(engine),
            &ONE_EMPTY_FUNCTION,
            root,
            code,
        )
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
    fn keeping_a_code_replaces_what_its_folder_held_for_that_code_alone() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let folder = root.path().join(engine_name(&engine));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("aa.older"), b"x").unwrap();
        fs::write(folder.join("bb.other"), b"x").unwrap();
        fs::write(folder.join(format!("aa.older.0{PART}")), b"x").unwrap();
        load(&engine, root.path(), "aa").unwrap();
        assert_eq!(
            names(&folder),
            [
                kept_names("aa"),
                vec![format!("aa.older.0{PART}"), "bb.other".to_owned()]
            ]
            .concat()
        );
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
    fn a_refused_code_is_compiled_once_and_its_refusal_kept_until_the_code_is_swept() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let wasm = b"not a module";
        let refused = || module(&engine, &name, wasm, root.path(), "aa").is_none();
        assert!(refused());
        let refusal = format!("aa.{}{REFUSED}", hex(&Sha256::digest(wasm)));
        let folder = root.path().join(&name);
        assert_eq!(names(&folder), vec![refusal.clone()]);
        let written = fs::metadata(folder.join(&refusal))
            .unwrap()
            .modified()
            .unwrap();
        assert!(refused());
        assert_eq!(held(&name, wasm, root.path(), "aa"), Some(Kept::Refused));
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
        let is_held = || held(&name, &ONE_EMPTY_FUNCTION, root.path(), "aa").is_some();
        load(&engine, root.path(), "aa").unwrap();
        let path = root.path().join(&name).join(kept_name("aa"));
        let good = fs::read(&path).unwrap();
        for at in (0..good.len()).step_by(good.len() / 16) {
            let mut bytes = good.clone();
            bytes[at] ^= 1;
            fs::remove_file(&path).unwrap();
            fs::write(&path, bytes).unwrap();
            assert!(!is_held(), "the byte at {at}");
            load(&engine, root.path(), "aa").unwrap();
            assert!(is_held());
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
