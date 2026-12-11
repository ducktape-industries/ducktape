//! Compiled modules kept on disk: under a root, one folder per engine named by its fingerprint,
//! and in it one file per code named by the code and the sha256 of the wasm compiled for it.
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
) -> io::Result<wasmtime::Result<Module>> {
    let folder = root.join(engine_name);
    let name = format!("{code}.{}", hex(&Sha256::digest(wasm)));
    let path = folder.join(&name);
    if path.try_exists()? {
        let kept = unsafe { Module::deserialize_file(engine, &path) };
        return kept.map(Ok).map_err(|error| unread(&path, error));
    }
    let image = match compile::image(engine, wasm) {
        Ok(image) => image,
        Err(error) => return Ok(Err(error)),
    };
    fs::create_dir_all(&folder)?;
    let part = folder.join(format!(
        "{name}.{}{PART}",
        PARTS.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&part, &image).and_then(|()| fs::File::open(&part)?.sync_data());
    if let Err(error) = written.and_then(|()| fs::rename(&part, &path)) {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    let older = format!("{code}.");
    for entry in fs::read_dir(&folder)? {
        let other = entry?.file_name();
        let other = other.to_string_lossy();
        let replaced = other.starts_with(&older) && !other.ends_with(PART) && other != name;
        if replaced {
            removed(fs::remove_file(folder.join(&*other)))?;
        }
    }
    let module = unsafe { Module::deserialize_file(engine, &path) };
    module.map(Ok).map_err(|error| unread(&path, error))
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

fn unread(path: &Path, error: wasmtime::Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "the compiled module {} does not read: {error}",
            path.display()
        ),
    )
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

    fn keep(engine: &Engine, root: &Path, code: &str) -> io::Result<wasmtime::Result<Module>> {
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
        keep(&engine, root.path(), "aa").unwrap().unwrap();
        let folder = root.path().join(engine_name(&engine));
        assert_eq!(names(&folder), vec![kept_name("aa")]);
        let kept = folder.join(kept_name("aa"));
        let written = fs::metadata(&kept).unwrap().modified().unwrap();
        let again = keep(&engine, root.path(), "aa").unwrap().unwrap();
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
        keep(&engine, root.path(), "aa").unwrap().unwrap();
        assert_eq!(
            names(&folder),
            vec![
                kept_name("aa"),
                format!("aa.older.0{PART}"),
                "bb.other".to_owned()
            ]
        );
    }

    #[test]
    fn a_sweep_keeps_the_named_codes_of_the_named_engines_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        keep(&engine, root.path(), "aa").unwrap().unwrap();
        keep(&engine, root.path(), "bb").unwrap().unwrap();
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
        assert_eq!(names(&folder), vec![kept_name("aa")]);
    }

    #[test]
    fn bytes_that_are_not_a_module_keep_nothing() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let name = engine_name(&engine);
        let compiled = module(&engine, &name, b"not a module", root.path(), "aa").unwrap();
        assert!(compiled.is_err());
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn a_kept_file_that_does_not_read_is_an_error_of_the_disk_not_of_the_program() {
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::default();
        let folder = root.path().join(engine_name(&engine));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(kept_name("aa")), b"torn").unwrap();
        let read = keep(&engine, root.path(), "aa");
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
