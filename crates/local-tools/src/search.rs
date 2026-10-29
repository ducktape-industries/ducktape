//! `grep` and `glob` in-process, as ripgrep searches: the same walk (it honours .gitignore and
//! skips hidden files), the same matcher and the same printed lines.
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use grep::printer::{StandardBuilder, SummaryBuilder, SummaryKind};
use grep::regex::RegexMatcherBuilder;
use grep::searcher::{BinaryDetection, SearcherBuilder};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use serde::Deserialize;

use crate::files::at;
use crate::serve::{Refused, Whole};

fn invalid(error: String) -> Refused {
    Refused { status: 400, error }
}

fn rooted(dir: &Path, path: Option<&str>) -> PathBuf {
    match path {
        Some(path) => at(dir, path),
        None => dir.to_owned(),
    }
}

fn walked(root: &Path, glob: Option<&str>) -> Result<Vec<PathBuf>, Refused> {
    if !root.exists() {
        return Err(Refused {
            status: 404,
            error: format!("no file {}", root.display()),
        });
    }
    let mut walk = WalkBuilder::new(root);
    walk.sort_by_file_name(|a, b| a.cmp(b));
    if let Some(glob) = glob {
        let mut over = OverrideBuilder::new(root);
        over.add(glob)
            .map_err(|error| invalid(format!("glob {glob:?}: {error}")))?;
        let over = over
            .build()
            .map_err(|error| invalid(format!("glob {glob:?}: {error}")))?;
        walk.overrides(over);
    }
    let files = walk
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(|entry| entry.into_path())
        .collect();
    Ok(files)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
    output_mode: Option<String>,
    before: Option<usize>,
    after: Option<usize>,
    context: Option<usize>,
    multiline: Option<bool>,
}

enum Mode {
    Content,
    Files,
    Count,
}

pub fn grep(dir: &Path, args: GrepArgs) -> Result<Whole, Refused> {
    let mode = match args.output_mode.as_deref() {
        None | Some("files_with_matches") => Mode::Files,
        Some("content") => Mode::Content,
        Some("count") => Mode::Count,
        Some(other) => {
            return Err(invalid(format!(
                "output_mode is {other:?}: content, files_with_matches or count"
            )));
        }
    };
    let multiline = args.multiline.unwrap_or(false);
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(args.ignore_case.unwrap_or(false))
        .multi_line(true)
        .dot_matches_new_line(multiline)
        .build(&args.pattern)
        .map_err(|error| invalid(format!("pattern {:?}: {error}", args.pattern)))?;
    let around = args.context.unwrap_or(0);
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .multi_line(multiline)
        .before_context(args.before.unwrap_or(around))
        .after_context(args.after.unwrap_or(around))
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .build();
    let root = rooted(dir, args.path.as_deref());
    let files = walked(&root, args.glob.as_deref())?;
    let printed = match mode {
        Mode::Content => {
            let mut printer = StandardBuilder::new().build_no_color(Vec::new());
            for file in &files {
                let sink = printer.sink_with_path(&matcher, file);
                let _ = searcher.search_path(&matcher, file, sink);
            }
            printer.into_inner().into_inner()
        }
        Mode::Files | Mode::Count => {
            let kind = match mode {
                Mode::Count => SummaryKind::Count,
                _ => SummaryKind::PathWithMatch,
            };
            let mut printer = SummaryBuilder::new().kind(kind).build_no_color(Vec::new());
            for file in &files {
                let sink = printer.sink_with_path(&matcher, file);
                let _ = searcher.search_path(&matcher, file, sink);
            }
            printer.into_inner().into_inner()
        }
    };
    let printed = String::from_utf8_lossy(&printed).into_owned();
    Ok(Whole::text(match printed.is_empty() {
        true => "no matches".to_owned(),
        false => printed,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobArgs {
    pattern: String,
    path: Option<String>,
}

pub fn glob(dir: &Path, args: GlobArgs) -> Result<Whole, Refused> {
    let root = rooted(dir, args.path.as_deref());
    let files = walked(&root, Some(&args.pattern))?;
    let mut dated: Vec<(SystemTime, PathBuf)> = files
        .into_iter()
        .map(|file| {
            let changed = file.metadata().and_then(|meta| meta.modified());
            (changed.unwrap_or(SystemTime::UNIX_EPOCH), file)
        })
        .collect();
    dated.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let listed: Vec<String> = dated
        .iter()
        .map(|(_, file)| file.display().to_string())
        .collect();
    Ok(Whole::text(match listed.is_empty() {
        true => "no files".to_owned(),
        false => listed.join("\n"),
    }))
}
