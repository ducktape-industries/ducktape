//! doc-tests: the rustdoc of target-used's cargo calls. cargo asks rustdoc for the documentation tests of
//! every library, and rustdoc compiles one through before it can say it has none; here a library whose
//! docs can hold no code is answered at once, and every other call is rustdoc's.
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, ExitCode};

const RUSTDOC: &str = "rustdoc";
const TESTS_OF: &str = "--test";
const DOC_LINES: [&str; 2] = ["///", "//!"];
const CODE: [&str; 4] = ["```", "~~~", "    ", "\t"];
const DOC_BLOCKS: [&str; 2] = ["/**", "/*!"];
const DOCS_FROM_ELSEWHERE: [&str; 5] = [
    "[doc =",
    ", doc =",
    "[path = \"",
    ", path = \"",
    "include!(",
];
const ATTRIBUTE_ON_ITS_OWN_LINE: [&str; 2] = ["doc =", "path = \""];

fn may_hold_code(line: &str) -> bool {
    let line = line.trim_start();
    let doc = DOC_LINES.iter().find_map(|mark| line.strip_prefix(mark));
    let opens = |marks: &[&str]| marks.iter().any(|mark| line.starts_with(mark));
    doc.is_some_and(|doc| CODE.iter().any(|code| doc.contains(code)))
        || opens(&DOC_BLOCKS)
        || opens(&ATTRIBUTE_ON_ITS_OWN_LINE)
        || DOCS_FROM_ELSEWHERE.iter().any(|mark| line.contains(mark))
}

fn docs_may_hold_code(folder: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let is_source = path.extension().is_some_and(|kind| kind == "rs");
        let may = match (is_source, path.is_dir()) {
            (_, true) => docs_may_hold_code(&path)?,
            (true, false) => fs::read_to_string(&path)?.lines().any(may_hold_code),
            (false, false) => false,
        };
        if may {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_no_tests(call: &[OsString]) -> bool {
    let asked = call.iter().position(|arg| arg == TESTS_OF);
    let library = asked.and_then(|at| call.get(at + 1));
    let folder = library.and_then(|library| Path::new(library).parent());
    folder.is_some_and(|folder| docs_may_hold_code(folder).is_ok_and(|may| !may))
}

fn main() -> ExitCode {
    let call: Vec<OsString> = std::env::args_os().skip(1).collect();
    if has_no_tests(&call) {
        return ExitCode::SUCCESS;
    }
    let error = Command::new(RUSTDOC).args(call).exec();
    eprintln!("doc-tests: {RUSTDOC}: {error}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_docs_that_can_hold_code_is_told_from_words_and_from_code() {
        let code = [
            "/// ```",
            "    //! ~~~rust",
            "///     let a = 1;",
            "///\tlet a = 1;",
            "/** A block, read by rustdoc whole. */",
            "#![doc = include_str!(\"../README.md\")]",
            "#[cfg_attr(unix, doc = \"words\")]",
            "    doc = include_str!(\"../README.md\")",
            "#[path = \"../elsewhere.rs\"]",
            "#[cfg_attr(unix, path = \"unix.rs\")]",
            "    path = \"unix.rs\"",
        ];
        let none = [
            "/// Words, and `code` among them.",
            "// ```",
            "    let doc = \"```\";",
            "    path = root.join(name);",
            "#[doc(hidden)]",
        ];
        assert_eq!(code.map(may_hold_code), [true; 11]);
        assert_eq!(none.map(may_hold_code), [false; 5]);
    }
}
