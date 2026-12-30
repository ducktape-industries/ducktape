//! target-used: runs one cargo call of a compute run and keeps what it reports using, or sweeps the
//! run's cargo target dir to exactly the units its kept calls used, each with its last incremental session,
//! and its cargo home to the git checkouts they built from and the crates its toolchain doesn't hold.
mod crates;
mod error;
mod record;
mod sweep;

use std::error::Error as _;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use error::{Error, Result};

const SWEEP: &str = "sweep";
const RECORD_AT: &str = "TARGET_USED";
const TARGET_AT: &str = "CARGO_TARGET_DIR";
const CARGO_HOME_AT: &str = "CARGO_HOME";
const CRATES_AT: &str = "CRATES";

/// What the command line asks for.
enum Asked {
    /// Run this cargo call and keep what it reports using.
    Record(Vec<OsString>),
    /// Sweep the target dir and the cargo home's git checkouts to what the kept calls used, and link the
    /// crates the toolchain holds.
    Sweep,
}

fn asked(args: Vec<OsString>) -> Result<Asked> {
    let Some(first) = args.first() else {
        return Err(Error::Usage);
    };
    let sweeps = first == SWEEP;
    match sweeps {
        true => Ok(Asked::Sweep),
        false => Ok(Asked::Record(args)),
    }
}

fn set(name: &'static str) -> Result<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .ok_or(Error::Unset(name))
}

fn run() -> Result<ExitCode> {
    let record = set(RECORD_AT)?;
    let cargo_home = set(CARGO_HOME_AT)?;
    let crates = std::env::var_os(CRATES_AT).map(PathBuf::from);
    match asked(std::env::args_os().skip(1).collect())? {
        Asked::Record(call) => {
            crates::stale_links_gone(&cargo_home, crates.as_deref())?;
            record::recorded(&call, &record)
        }
        Asked::Sweep => {
            sweep::swept(&set(TARGET_AT)?, &cargo_home, &record)?;
            crates::linked(&cargo_home, crates.as_deref())?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => refused(&error),
    }
}

fn refused(error: &Error) -> ExitCode {
    let mut said = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        said = format!("{said}: {next}");
        cause = next.source();
    }
    eprintln!("target-used: {said}");
    ExitCode::FAILURE
}
