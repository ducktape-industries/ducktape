//! unit-session: the rustc wrapper of target-used's cargo calls. cargo names one folder for the
//! incremental sessions of every unit; here a unit's go in a folder of its own inside it, named by its
//! crate and by the hash its other files carry, where they carry one, so a sweep knows whose they are.
use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, ExitCode};

const CRATE_NAME: &str = "--crate-name";
const CODEGEN: &str = "-C";
const UNIT_HASH: &str = "extra-filename=";
const INCREMENTAL: &str = "incremental=";

fn values<'a>(call: &'a [OsString], option: &str) -> impl Iterator<Item = (usize, &'a str)> {
    let named = (call.windows(2).enumerate()).filter(move |(_, pair)| pair[0] == option);
    named.filter_map(|(at, pair)| Some((at + 1, pair[1].to_str()?)))
}

fn codegen<'a>(call: &'a [OsString], named: &str) -> Option<(usize, &'a str)> {
    values(call, CODEGEN).find_map(|(at, value)| Some((at, value.strip_prefix(named)?)))
}

fn in_a_folder_of_its_own(mut call: Vec<OsString>) -> Vec<OsString> {
    let unit = values(&call, CRATE_NAME).next();
    let shared = codegen(&call, INCREMENTAL);
    let Some(((_, name), (at, shared))) = unit.zip(shared) else {
        return call;
    };
    let hash = codegen(&call, UNIT_HASH).map_or("", |(_, hash)| hash);
    let own = Path::new(shared).join(format!("{name}{hash}"));
    let mut asked = OsString::from(INCREMENTAL);
    asked.push(own);
    call[at] = asked;
    call
}

fn main() -> ExitCode {
    let mut call = std::env::args_os().skip(1);
    let Some(rustc) = call.next() else {
        eprintln!("usage: unit-session rustc <args>, as cargo calls its RUSTC_WRAPPER");
        return ExitCode::FAILURE;
    };
    let call = in_a_folder_of_its_own(call.collect());
    let error = Command::new(&rustc).args(call).exec();
    eprintln!("unit-session: {}: {error}", rustc.display());
    ExitCode::FAILURE
}
