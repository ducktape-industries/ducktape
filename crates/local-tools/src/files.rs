//! `read`, `write` and `edit`: a file's text with line numbers as Claude Code's Read gives it, an
//! image as its own bytes, a PDF as its text page by page or one page drawn; a write or an edit
//! lands whole, through a file beside it renamed over it.
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde_json::json;

use crate::serve::{Refused, Whole};

fn refused(status: u16, error: String) -> Refused {
    Refused { status, error }
}

pub fn at(dir: &Path, path: &str) -> PathBuf {
    dir.join(path)
}

fn io_refused(path: &Path, error: std::io::Error) -> Refused {
    match error.kind() {
        ErrorKind::NotFound => refused(404, format!("no file {}", path.display())),
        _ => refused(400, format!("{}: {error}", path.display())),
    }
}

fn file_bytes(path: &Path) -> Result<Vec<u8>, Refused> {
    let meta = fs::metadata(path).map_err(|error| io_refused(path, error))?;
    if meta.is_dir() {
        return Err(refused(400, format!("{} is a directory", path.display())));
    }
    fs::read(path).map_err(|error| io_refused(path, error))
}

fn utf8(path: &Path, bytes: Vec<u8>) -> Result<String, Refused> {
    String::from_utf8(bytes).map_err(|_| {
        refused(
            415,
            format!(
                "{} is neither UTF-8 text, a png, jpeg, gif or webp image, nor a PDF",
                path.display()
            ),
        )
    })
}

pub fn image(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    pages: Option<u32>,
}

pub fn numbered(text: &str, offset: Option<usize>, limit: Option<usize>) -> String {
    let first = offset.unwrap_or(1).max(1);
    let lines = text.lines().enumerate().skip(first - 1);
    let lines: Box<dyn Iterator<Item = (usize, &str)>> = match limit {
        Some(limit) => Box::new(lines.take(limit)),
        None => Box::new(lines),
    };
    let mut said = String::new();
    for (index, line) in lines {
        said.push_str(&format!("{:>6}\t{line}\n", index + 1));
    }
    said
}

fn ran(command: &mut Command, tool: &str) -> Result<Vec<u8>, Refused> {
    let output = command
        .output()
        .map_err(|error| refused(500, format!("{tool} could not run: {error}")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(refused(
            500,
            format!("{tool} failed ({}): {}", output.status, said.trim()),
        ));
    }
    Ok(output.stdout)
}

fn pdf(path: &Path, page: Option<u32>, id: u64) -> Result<Whole, Refused> {
    let Some(page) = page else {
        let text = ran(
            Command::new("pdftotext").arg("-layout").arg(path).arg("-"),
            "pdftotext",
        )?;
        let text = String::from_utf8_lossy(&text);
        let pages: Vec<String> = text
            .split('\u{c}')
            .enumerate()
            .filter(|(_, page)| !page.trim().is_empty())
            .map(|(index, page)| format!("--- page {} ---\n{page}", index + 1))
            .collect();
        return Ok(Whole::text(pages.join("\n")));
    };
    let dir = crate::runs::logs();
    fs::create_dir_all(&dir).map_err(|error| io_refused(&dir, error))?;
    let root = dir.join(format!("page-{id}"));
    let number = page.to_string();
    ran(
        Command::new("pdftoppm")
            .args(["-png", "-singlefile", "-f", &number, "-l", &number])
            .arg(path)
            .arg(&root),
        "pdftoppm",
    )?;
    let drawn = root.with_extension("png");
    let bytes = fs::read(&drawn).map_err(|error| io_refused(&drawn, error))?;
    let _ = fs::remove_file(&drawn);
    Ok(Whole::bytes("image/png", bytes))
}

pub fn read(dir: &Path, args: ReadArgs, id: u64) -> Result<Whole, Refused> {
    let path = at(dir, &args.path);
    let bytes = file_bytes(&path)?;
    if let Some(media) = image(&bytes) {
        return Ok(Whole::bytes(media, bytes));
    }
    if bytes.starts_with(b"%PDF-") {
        return pdf(&path, args.pages, id);
    }
    if args.pages.is_some() {
        return Err(refused(
            400,
            format!("pages reads a PDF, and {} is none", path.display()),
        ));
    }
    let text = utf8(&path, bytes)?;
    Ok(Whole::text(numbered(&text, args.offset, args.limit)))
}

fn landed(path: &Path, bytes: &[u8], id: u64) -> Result<(), Refused> {
    let parent = path
        .parent()
        .ok_or_else(|| refused(400, format!("{} names no file", path.display())))?;
    fs::create_dir_all(parent).map_err(|error| io_refused(parent, error))?;
    let name = path
        .file_name()
        .ok_or_else(|| refused(400, format!("{} names no file", path.display())))?;
    let beside = parent.join(format!(
        ".{}.local-harness-{}-{id}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let kept = fs::metadata(path)
        .ok()
        .map(|meta| meta.permissions().mode());
    let wrote = fs::write(&beside, bytes).and_then(|()| match kept {
        Some(mode) => fs::set_permissions(&beside, fs::Permissions::from_mode(mode)),
        None => Ok(()),
    });
    let landed = wrote.and_then(|()| fs::rename(&beside, path));
    landed.map_err(|error| {
        let _ = fs::remove_file(&beside);
        io_refused(path, error)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    path: String,
    content: String,
}

pub fn write(dir: &Path, args: WriteArgs, id: u64) -> Result<Whole, Refused> {
    let path = at(dir, &args.path);
    if path.is_dir() {
        return Err(refused(400, format!("{} is a directory", path.display())));
    }
    landed(&path, args.content.as_bytes(), id)?;
    let said = json!({ "path": path, "size": args.content.len() });
    Ok(Whole::json(&said))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    path: String,
    old: String,
    new: String,
    all: Option<bool>,
}

pub fn edit(dir: &Path, args: EditArgs, id: u64) -> Result<Whole, Refused> {
    let path = at(dir, &args.path);
    if args.old.is_empty() {
        return Err(refused(
            400,
            "old is empty: name the text to replace".into(),
        ));
    }
    if args.old == args.new {
        return Err(refused(400, "old and new are the same text".into()));
    }
    let text = utf8(&path, file_bytes(&path)?)?;
    let found = text.matches(&args.old).count();
    let all = args.all.unwrap_or(false);
    let replaced = match (found, all) {
        (0, _) => {
            return Err(refused(409, format!("old is not in {}", path.display())));
        }
        (1, _) | (_, true) => found,
        (found, false) => {
            return Err(refused(
                409,
                format!(
                    "old occurs {found} times in {}: give more of the text around it, or all",
                    path.display()
                ),
            ));
        }
    };
    let edited = text.replace(&args.old, &args.new);
    landed(&path, edited.as_bytes(), id)?;
    Ok(Whole::json(&json!({ "path": path, "replaced": replaced })))
}
