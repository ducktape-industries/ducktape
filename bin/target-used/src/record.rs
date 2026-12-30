//! One cargo call run with its JSON messages asked for: the messages naming what the build used go
//! to the run's record with the inode of each file they name, and every other line passes through. The
//! call keeps the incremental sessions its profiles ask for, each where the sweep finds whose it is, and
//! asks rustdoc for no documentation tests of a library whose docs hold no code.
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde::Deserialize;

use std::os::unix::fs::MetadataExt as _;

use serde_json::Value;

use crate::error::{Error, Result, at};

const INODES: &str = "inodes";
const FILENAMES: &str = "filenames";
const EXECUTABLE: &str = "executable";
const MESSAGES_ASKED: &str = "--message-format=json-render-diagnostics";
const MESSAGE_FORMAT: &str = "--message-format";
const TARGET_DIR: &str = "--target-dir";
const END_OF_OPTIONS: &str = "--";
const STDOUT: &str = "stdout";
const NO_SESSIONS: &str = "CARGO_INCREMENTAL";
const RUSTC_WRAPPER: &str = "RUSTC_WRAPPER";
const UNIT_SESSION: &str = "unit-session";
const RUSTDOC: &str = "RUSTDOC";
const DOC_TESTS: &str = "doc-tests";

/// What one line of the call's stdout is.
enum Line {
    /// A message naming what the build used, for the record.
    Kept,
    /// One of cargo's other messages, which nobody reads.
    Cargos,
    /// The build's own output, passed through.
    Passed,
}

/// The reasons cargo's messages carry.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Reason {
    /// A unit's outputs.
    CompilerArtifact,
    /// A build script's run.
    BuildScriptExecuted,
    /// A compiler diagnostic.
    CompilerMessage,
    /// The end of the build.
    BuildFinished,
}

/// One of cargo's messages, as far as its reason.
#[derive(Deserialize)]
struct Message {
    reason: Reason,
}

fn line_of(line: &[u8]) -> Line {
    let Ok(message) = serde_json::from_slice::<Message>(line) else {
        return Line::Passed;
    };
    match message.reason {
        Reason::CompilerArtifact | Reason::BuildScriptExecuted => Line::Kept,
        Reason::CompilerMessage | Reason::BuildFinished => Line::Cargos,
    }
}

fn names_a_message_format(arg: &OsStr) -> bool {
    let Some(arg) = arg.to_str() else {
        return false;
    };
    let names_its_value_apart = arg == MESSAGE_FORMAT;
    let names_it_inline = arg
        .strip_prefix(MESSAGE_FORMAT)
        .is_some_and(|rest| rest.starts_with('='));
    names_its_value_apart || names_it_inline
}

fn end_of_options(call: &[OsString]) -> usize {
    (call.iter())
        .position(|arg| arg == END_OF_OPTIONS)
        .unwrap_or(call.len())
}

/// The target dir the call names itself, over the one its env sets.
pub fn target_dir_named(call: &[OsString]) -> Option<PathBuf> {
    let options = &call[..end_of_options(call)];
    let inline = |arg: &OsString| {
        arg.to_str()?
            .strip_prefix(TARGET_DIR)?
            .strip_prefix('=')
            .map(PathBuf::from)
    };
    let apart = (options.iter())
        .position(|arg| arg == TARGET_DIR)
        .and_then(|at| options.get(at + 1))
        .map(PathBuf::from);
    apart.or_else(|| options.iter().find_map(inline))
}

/// The call as `recorded` runs it, its messages asked for: refused where it names a format of its own.
pub fn messages_asked(call: &[OsString]) -> Result<Vec<OsString>> {
    let options_end = end_of_options(call);
    let names_a_format = call[..options_end]
        .iter()
        .any(|arg| names_a_message_format(arg));
    if names_a_format {
        return Err(Error::MessageFormatNamed);
    }
    let mut asked = call.to_vec();
    asked.insert(options_end, MESSAGES_ASKED.into());
    Ok(asked)
}

fn inode_of(file: &Value) -> Option<Value> {
    let meta = fs::metadata(file.as_str()?).ok()?;
    Some(Value::from(vec![meta.dev(), meta.ino()]))
}

fn with_its_unit_files(line: &[u8]) -> Result<Vec<u8>> {
    let unread = |source| Error::Unread {
        path: Path::new(STDOUT).to_path_buf(),
        source,
    };
    let mut message: Value = serde_json::from_slice(line).map_err(unread)?;
    let files = (message.get(FILENAMES).and_then(Value::as_array).into_iter())
        .flatten()
        .chain(message.get(EXECUTABLE));
    let inodes: Vec<Value> = files.filter_map(inode_of).collect();
    if let Some(fields) = message.as_object_mut() {
        fields.insert(INODES.to_owned(), Value::from(inodes));
    }
    let mut kept = serde_json::to_vec(&message).map_err(unread)?;
    kept.push(b'\n');
    Ok(kept)
}

pub fn recorded(asked: &[OsString], record: &Path) -> Result<ExitCode> {
    let Some((program, args)) = asked.split_first() else {
        return Err(Error::Usage);
    };
    fs::create_dir_all(record).map_err(at(record))?;
    let kept_at = record.join(format!("{}.jsonl", std::process::id()));
    let mut kept = (OpenOptions::new().create(true).append(true))
        .open(&kept_at)
        .map_err(at(&kept_at))?;
    let program_at = Path::new(program);
    let own = std::env::current_exe().map_err(at(Path::new(UNIT_SESSION)))?;
    let mut child = (Command::new(program).args(args).stdout(Stdio::piped()))
        .env_remove(NO_SESSIONS)
        .env(RUSTC_WRAPPER, own.with_file_name(UNIT_SESSION))
        .env(RUSTDOC, own.with_file_name(DOC_TESTS))
        .spawn()
        .map_err(at(program_at))?;
    let Some(stdout) = child.stdout.take() else {
        return Err(at(program_at)(io::ErrorKind::BrokenPipe.into()));
    };
    let mut lines = BufReader::new(stdout);
    let mut passed = io::stdout().lock();
    let mut line = Vec::new();
    while lines.read_until(b'\n', &mut line).map_err(at(program_at))? > 0 {
        match line_of(&line) {
            Line::Kept => kept
                .write_all(&with_its_unit_files(&line)?)
                .map_err(at(&kept_at))?,
            Line::Cargos => {}
            Line::Passed => (passed.write_all(&line))
                .and_then(|()| passed.flush())
                .map_err(at(Path::new(STDOUT)))?,
        }
        line.clear();
    }
    let status = child.wait().map_err(at(program_at))?;
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Ok(code.map_or(ExitCode::FAILURE, ExitCode::from))
}
