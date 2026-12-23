//! `fixture-pack BUILT PACKED`: copies each fixture's wasm from BUILT into PACKED, the interface a
//! fixture declares embedded as its `ducktape.schema` section the way a founding packs a program's.
use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use abi::section::schema::SECTION;
use wasm_encoder::{CustomSection, Encode as _, Section as _};

type Interface = fn() -> io::Result<Vec<u8>>;

const INTERFACES: &[(&str, Interface)] = &[
    ("fixture_programs", fixture_programs::interface),
    ("fixture_valset", fixture_valset::interface),
];

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let (Some(built), Some(packed)) = (args.next(), args.next()) else {
        eprintln!("usage: fixture-pack BUILT PACKED");
        return ExitCode::FAILURE;
    };
    match pack(&built, &packed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fixture-pack: {error}");
            ExitCode::FAILURE
        }
    }
}

fn pack(built: &Path, packed: &Path) -> io::Result<()> {
    fresh(packed)?;
    for entry in fs::read_dir(built)? {
        let entry = entry?;
        let path = entry.path();
        let wasm = path
            .extension()
            .is_some_and(|extension| extension == "wasm");
        if !wasm {
            continue;
        }
        let mut code = fs::read(&path)?;
        if let Some(interface) = declared(&path) {
            embed(&mut code, interface()?);
        }
        fs::write(packed.join(entry.file_name()), code)?;
    }
    Ok(())
}

fn fresh(dir: &Path) -> io::Result<()> {
    let removed = fs::remove_dir_all(dir);
    if let Err(error) = removed
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    fs::create_dir_all(dir)
}

fn declared(path: &Path) -> Option<Interface> {
    let stem = path.file_stem()?.to_str()?;
    let (_, interface) = INTERFACES.iter().find(|(fixture, _)| *fixture == stem)?;
    Some(*interface)
}

fn embed(code: &mut Vec<u8>, schema: Vec<u8>) {
    let section = CustomSection {
        name: Cow::Borrowed(SECTION),
        data: Cow::Owned(schema),
    };
    code.push(section.id());
    section.encode(code);
}
