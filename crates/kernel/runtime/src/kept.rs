//! Compiled modules kept on disk: under a root, one folder per engine named by its fingerprint,
//! and in it one file per code named by the code and the sha256 of the wasm compiled for it, with
//! its own digest beside it. A file that is not its digest's is compiled again, never run.
use std::collections::BTreeSet;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use wasmtime::{Engine, Module};

use crate::compile;

const PART: &str = ".part";
const SUM: &str = ".sum";

static PARTS: AtomicU64 = AtomicU64::new(0);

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
) -> wasmtime::Result<Module> {
    let folder = root.join(engine_name);
    let name = format!("{code}.{}", hex(&Sha256::digest(wasm)));
    if let Some(kept) = read(engine, &folder, &name) {
        return Ok(kept);
    }
    let image = compile::image(engine, wasm)?;
    let module = unsafe { Module::deserialize(engine, &image) }?;
    if let Err(error) = keep(&folder, code, &name, &image) {
        tracing::warn!(target: "ducktape::runtime", event = "module_unkept", folder = %folder.display(), %error, "a compiled module could not be kept on disk; it runs from memory and the next start compiles it again");
        return Ok(module);
    }
    Ok(read(engine, &folder, &name).unwrap_or(module))
}

fn read(engine: &Engine, folder: &Path, name: &str) -> Option<Module> {
    let path = folder.join(name);
    let image = fs::read(&path).ok()?;
    let sum = fs::read(folder.join(summed(name))).ok()?;
    let intact = Sha256::digest(&image)[..] == sum[..];
    if !intact {
        return None;
    }
    unsafe { Module::deserialize_file(engine, &path) }.ok()
}

fn keep(folder: &Path, code: &str, name: &str, image: &[u8]) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let sum = summed(name);
    replace(folder, &sum, &Sha256::digest(image))?;
    replace(folder, name, image)?;
    let older = format!("{code}.");
    for entry in fs::read_dir(folder)? {
        let other = entry?.file_name();
        let other = other.to_string_lossy();
        let of_this_code = other.starts_with(&older) && !other.ends_with(PART);
        let current = other == name || other == sum;
        let replaced = of_this_code && !current;
        if replaced {
            removed(fs::remove_file(folder.join(&*other)))?;
        }
    }
    Ok(())
}

fn replace(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let n = PARTS.fetch_add(1, Ordering::Relaxed);
    let part = folder.join(format!("{name}.{n}{PART}"));
    let written = fs::write(&part, bytes).and_then(|()| fs::File::open(&part)?.sync_data());
    let placed = written.and_then(|()| fs::rename(&part, folder.join(name)));
    if placed.is_err() {
        let _ = fs::remove_file(&part);
    }
    placed
}

fn summed(name: &str) -> String {
    format!("{name}{SUM}")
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
        vec![kept_name(code), summed(&kept_name(code))]
    }

    fn kept(engine: &Engine, root: &Path, code: &str) -> wasmtime::Result<Module> {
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
        kept(&engine, root.path(), "aa").unwrap();
        let folder = root.path().join(engine_name(&engine));
        assert_eq!(names(&folder), kept_names("aa"));
        let at = folder.join(kept_name("aa"));
        let written = fs::metadata(&at).unwrap().modified().unwrap();
        let again = kept(&engine, root.path(), "aa").unwrap();
        assert!(Engine::same(again.engine(), &engine));
        assert_eq!(fs::metadata(&at).unwrap().modified().unwrap(), written);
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
        kept(&engine, root.path(), "aa").unwrap();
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
        kept(&engine, root.path(), "aa").unwrap();
        kept(&engine, root.path(), "bb").unwrap();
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
    fn bytes_that_are_not_a_module_keep_nothing() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let compiled = module(&engine, &name, b"not a module", root.path(), "aa");
        assert!(compiled.is_err());
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn a_kept_file_that_does_not_read_is_compiled_again_and_replaced() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let folder = root.path().join(engine_name(&engine));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(kept_name("aa"));
        fs::write(&path, b"torn").unwrap();
        kept(&engine, root.path(), "aa").unwrap();
        assert_ne!(fs::read(&path).unwrap(), b"torn");
    }

    #[test]
    fn a_kept_file_one_bit_of_which_flipped_is_never_run() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        kept(&engine, root.path(), "aa").unwrap();
        let path = root.path().join(engine_name(&engine)).join(kept_name("aa"));
        let good = fs::read(&path).unwrap();
        for at in (0..good.len()).step_by(good.len() / 16) {
            let mut bytes = good.clone();
            bytes[at] ^= 1;
            fs::remove_file(&path).unwrap();
            fs::write(&path, bytes).unwrap();
            kept(&engine, root.path(), "aa").unwrap();
            assert_eq!(fs::read(&path).unwrap(), good, "the byte at {at}");
        }
    }

    #[test]
    fn a_folder_that_takes_no_file_still_answers_the_module() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("images");
        fs::write(&root, b"a file where the folder belongs").unwrap();
        kept(&Engine::default(), &root, "aa").unwrap();
    }
}
