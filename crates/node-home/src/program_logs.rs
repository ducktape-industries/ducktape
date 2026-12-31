//! What programs placed on this computer log there: a folder for each under `program-logs/` in the halo's home,
//! its lines in files of a bounded size, the oldest file let go as a new one begins. The halo alone writes them, no
//! program names a place in them or reads one, and the user the halo runs as alone opens them. So whoever sits at the
//! computer reads them here (`ducktape logs <program>`), and nobody else does but by what the halo answers itself.
//!
//! A line is `<number> <time> <run> <halo or program> <text>`. Numbers go on for as long as the log stands.
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use abi::role::halo::LogLines;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime as _, SystemTime};

use crate::names::{HALO, PROGRAM_LOGS};

/// What Kubernetes keeps of a container unless told otherwise: five files of ten mebibytes.
pub const FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const FILES: usize = 5;

/// The most bytes of one line's text.
pub const LINE_BYTES: usize = 2 * 1024;

/// More than any line with all that stands before its text.
const TAIL_BYTES: u64 = 2 * LINE_BYTES as u64;

const ENDING: &str = ".log";
/// What stands for the `/` of a program's name in its folder's.
const SLASH: &str = "@";

/// Who wrote a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Halo,
    Program,
}

impl fmt::Display for By {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            By::Halo => "halo",
            By::Program => "program",
        })
    }
}

pub fn root(home: &Path) -> PathBuf {
    home.join(PROGRAM_LOGS)
}

fn folder(root: &Path, program: &str) -> PathBuf {
    root.join(program.replace('/', SLASH))
}

/// The programs a log is kept of under `root`, by name: a folder each. Whatever else lies there is none of theirs, as
/// what a Mac's Finder leaves in a folder it showed.
pub fn programs(root: &Path) -> io::Result<BTreeSet<String>> {
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        entries => entries?,
    };
    let mut programs = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            programs.insert(entry.file_name().to_string_lossy().replace(SLASH, "/"));
        }
    }
    Ok(programs)
}

pub fn removed(root: &Path, program: &str) -> io::Result<()> {
    match fs::remove_dir_all(folder(root, program)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// How much a log holds.
#[derive(Clone, Copy, Debug)]
struct Room {
    file: u64,
    files: usize,
}

const ROOM: Room = Room {
    file: FILE_BYTES,
    files: FILES,
};

/// The log of one program, as the halo writes it.
#[derive(Debug)]
pub struct ProgramLog {
    folder: PathBuf,
    room: Room,
    written: Option<Written>,
    /// The number of the next line.
    next: u64,
    /// How many lines the disk took none of since the last it took.
    missed: u64,
}

/// The file the log goes on in.
#[derive(Debug)]
struct Written {
    file: File,
    bytes: u64,
}

impl ProgramLog {
    pub fn open(root: &Path, program: &str) -> io::Result<ProgramLog> {
        ProgramLog::with_room(root, program, ROOM)
    }

    fn with_room(root: &Path, program: &str, room: Room) -> io::Result<ProgramLog> {
        let folder = folder(root, program);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;
        let last = files(&folder)?.pop();
        let taken_up = last.map(|last| taken_up(&last)).transpose()?;
        let (written, next) = match taken_up {
            Some((written, next)) => (Some(written), next),
            None => (None, 0),
        };
        Ok(ProgramLog {
            folder,
            room,
            written,
            next,
            missed: 0,
        })
    }

    /// Writes one line, its text as [`shown`] makes it. One the disk does not take is counted, and the next it takes
    /// has a line before it that says how many are missing.
    pub fn write(&mut self, run: Option<u64>, by: By, text: &str) {
        let missed = self.missed;
        if missed > 0 {
            let said =
                format!("{missed} lines are missing here: this computer's disk did not take them");
            if self.put(run, By::Halo, &said).is_err() {
                self.missed += 1;
                return;
            }
            self.missed = 0;
        }
        if self.put(run, by, text).is_err() {
            self.missed += 1;
        }
    }

    fn put(&mut self, run: Option<u64>, by: By, text: &str) -> io::Result<()> {
        let run = run.map_or_else(|| "-".to_owned(), |run| run.to_string());
        let line = format!("{} {} {run} {by} {}\n", self.next, now(), shown(text));
        let bytes = line.len() as u64;
        let written = self.room_for(bytes)?;
        if let Err(error) = written.file.write_all(line.as_bytes()) {
            let _ = written.file.set_len(written.bytes);
            return Err(error);
        }
        written.bytes += bytes;
        self.next += 1;
        Ok(())
    }

    fn room_for(&mut self, line: u64) -> io::Result<&mut Written> {
        let is_full = |written: &Written| written.bytes + line > self.room.file;
        if self.written.as_ref().is_none_or(is_full) {
            self.written = None;
            let past = files(&self.folder)?;
            let let_go = (past.len() + 1).saturating_sub(self.room.files);
            for FileOf { at, .. } in &past[..let_go] {
                fs::remove_file(at)?;
            }
            let named = format!("{:020}{ENDING}", self.next);
            self.written = Some(Written {
                file: appended(&self.folder.join(named))?,
                bytes: 0,
            });
        }
        (self.written.as_mut()).ok_or_else(|| io::Error::other("the log has no file"))
    }
}

fn appended(at: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(at)
}

/// One file of a log, by the number its first line has.
#[derive(Debug)]
struct FileOf {
    first: u64,
    at: PathBuf,
}

/// The files of a log, the oldest first.
fn files(folder: &Path) -> io::Result<Vec<FileOf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let at = entry?.path();
        let named = at.file_name().and_then(|name| name.to_str());
        let first = named.and_then(|name| name.strip_suffix(ENDING)?.parse().ok());
        files.extend(first.map(|first| FileOf { first, at }));
    }
    files.sort_unstable_by_key(|file| file.first);
    Ok(files)
}

/// The file a log ended in as it stands on the disk, and the number its next line has. A line that was cut short as
/// the computer went down is taken off.
fn taken_up(last: &FileOf) -> io::Result<(Written, u64)> {
    let mut read = File::open(&last.at)?;
    let bytes = read.metadata()?.len();
    let from = bytes.saturating_sub(TAIL_BYTES);
    read.seek(SeekFrom::Start(from))?;
    let mut tail = Vec::new();
    read.read_to_end(&mut tail)?;
    let whole = whole_lines(&tail);
    let kept = from + whole.len() as u64;
    let file = appended(&last.at)?;
    if kept < bytes {
        file.set_len(kept)?;
    }
    let last_line = whole
        .split(|byte| *byte == b'\n')
        .rfind(|line| !line.is_empty());
    let number = last_line.and_then(|line| number(&String::from_utf8_lossy(line)));
    let next = number.map_or(last.first, |number| number + 1);
    Ok((Written { file, bytes: kept }, next))
}

fn whole_lines(read: &[u8]) -> &[u8] {
    let ends = read.iter().rposition(|byte| *byte == b'\n');
    &read[..ends.map_or(0, |last| last + 1)]
}

fn number(line: &str) -> Option<u64> {
    line.split(' ').next()?.parse().ok()
}

/// The newest lines of a program's log, `lines` of them at the most and `bytes` of text, or those before the line
/// numbered `before`. One line is answered whatever its size.
pub fn read(
    root: &Path,
    program: &str,
    before: Option<u64>,
    lines: usize,
    bytes: usize,
) -> io::Result<LogLines> {
    let mut newest_first: Vec<String> = Vec::new();
    let mut taken = 0;
    let mut older = None;
    let is_asked = |number: u64| before.is_none_or(|before| number < before);
    let files = files(&folder(root, program))?;
    'files: for file in files.iter().rev().filter(|file| is_asked(file.first)) {
        let text = match fs::read(&file.at) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            text => text?,
        };
        let text = String::from_utf8_lossy(whole_lines(&text));
        for line in text.lines().rev() {
            let Some(number) = number(line).filter(|number| is_asked(*number)) else {
                continue;
            };
            let is_room = newest_first.len() < lines && taken + line.len() < bytes;
            if !is_room && !newest_first.is_empty() {
                older = Some(number + 1);
                break 'files;
            }
            taken += line.len() + 1;
            newest_first.push(line.to_owned());
        }
    }
    newest_first.reverse();
    let mut text = newest_first.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(LogLines { text, older })
}

/// The newest `lines` of a program's log, for whoever sits at the computer: out of the workspace of the halo that keeps
/// it, or of the node that halo runs in.
pub fn told(workspace: &Path, program: &str, lines: usize) -> Result<String, String> {
    let unread = |error: io::Error| format!("the log of {program} does not read: {error}");
    let mut kept = BTreeSet::new();
    for home in [workspace.to_owned(), workspace.join(HALO)] {
        let root = root(&home);
        let here = programs(&root).map_err(unread)?;
        if here.contains(program) {
            let read = read(&root, program, None, lines, usize::MAX);
            return read.map(|read| read.text).map_err(unread);
        }
        kept.extend(here);
    }
    let kept: Vec<String> = kept.into_iter().collect();
    let kept = match kept.is_empty() {
        true => "none".to_owned(),
        false => kept.join(", "),
    };
    let workspace = workspace.display();
    Err(format!(
        "{workspace} keeps no log of {program}; those it keeps: {kept}"
    ))
}

fn now() -> String {
    let mut now = String::new();
    let _ = SystemTime.format_time(&mut Writer::new(&mut now));
    now
}

/// A text as one line: what would end it, or move the cursor of the terminal it is read at, is written out, so no
/// program writes a line that reads as another's. One past [`LINE_BYTES`] is cut there and says by how much.
fn shown(text: &str) -> String {
    let mut shown = String::with_capacity(text.len().min(LINE_BYTES));
    for (at, letter) in text.char_indices() {
        let is_written_out = letter.is_control() && letter != '\t';
        let before = shown.len();
        match is_written_out {
            true => shown.extend(letter.escape_default()),
            false => shown.push(letter),
        }
        if shown.len() > LINE_BYTES {
            shown.truncate(before);
            shown.push_str(&format!(" … {} more bytes", text.len() - at));
            break;
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    const MODEL: &str = "ducktape-industries/model";

    fn log(root: &Path, room: Room) -> ProgramLog {
        ProgramLog::with_room(root, MODEL, room).unwrap()
    }

    fn wrote(root: &Path, room: Room, lines: std::ops::Range<u64>) {
        let mut log = log(root, room);
        for line in lines {
            log.write(Some(7), By::Program, &format!("line {line}"));
        }
    }

    /// Each line's number and all of it from its run on.
    fn said(read: &LogLines) -> Vec<(u64, String)> {
        let said = read.text.lines().map(|line| {
            let mut parts = line.splitn(3, ' ');
            let number = parts.next().unwrap().parse().unwrap();
            (number, parts.nth(1).unwrap().to_owned())
        });
        said.collect()
    }

    fn numbers(read: &LogLines) -> Vec<u64> {
        said(read).into_iter().map(|(number, _)| number).collect()
    }

    fn all(root: &Path) -> LogLines {
        read(root, MODEL, None, usize::MAX, usize::MAX).unwrap()
    }

    #[test]
    fn a_log_goes_on_where_it_ended_and_its_user_alone_opens_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = root(dir.path());
        wrote(&root, ROOM, 0..2);
        let mut again = log(&root, ROOM);
        again.write(None, By::Halo, "the code does not load");
        let read = all(&root);
        let expected = [
            (0, "7 program line 0"),
            (1, "7 program line 1"),
            (2, "- halo the code does not load"),
        ];
        assert_eq!(
            said(&read),
            expected.map(|(number, line)| (number, line.to_owned()))
        );
        assert_eq!(read.older, None);
        assert_eq!(programs(&root).unwrap(), [MODEL.to_owned()].into());
        let folder = folder(&root, MODEL);
        let mode = |at: &Path| fs::metadata(at).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&files(&folder).unwrap()[0].at), 0o600);
        removed(&root, MODEL).unwrap();
        removed(&root, MODEL).unwrap();
        assert_eq!(programs(&root).unwrap(), BTreeSet::new());
    }

    #[test]
    fn the_oldest_file_goes_as_a_new_one_begins_and_no_more_than_its_room_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let room = Room {
            file: 200,
            files: 3,
        };
        wrote(dir.path(), room, 0..40);
        let kept = files(&folder(dir.path(), MODEL)).unwrap();
        assert_eq!(kept.len(), 3);
        for file in &kept {
            assert!(fs::metadata(&file.at).unwrap().len() <= room.file);
        }
        let numbers = numbers(&all(dir.path()));
        assert_eq!(numbers.first(), Some(&kept[0].first));
        assert_eq!(numbers.last(), Some(&39));
        assert!(numbers.is_sorted_by(|one, next| one + 1 == *next));
    }

    #[test]
    fn older_lines_are_read_on_from_the_ones_before_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let room = Room {
            file: 200,
            files: 100,
        };
        wrote(dir.path(), room, 0..40);
        let mut before = None;
        let mut pages: Vec<Vec<u64>> = Vec::new();
        loop {
            let page = read(dir.path(), MODEL, before, 15, usize::MAX).unwrap();
            pages.push(numbers(&page));
            before = page.older;
            if before.is_none() {
                break;
            }
        }
        let expected: [Vec<u64>; 3] = [(25..40).collect(), (10..25).collect(), (0..10).collect()];
        assert_eq!(pages, expected);
        let by_bytes = read(dir.path(), MODEL, None, usize::MAX, 100).unwrap();
        assert!(by_bytes.text.len() <= 100);
        assert_eq!(by_bytes.older, numbers(&by_bytes).first().copied());
        let one = read(dir.path(), MODEL, None, 0, 0).unwrap();
        assert_eq!(numbers(&one), [39]);
    }

    #[test]
    fn whoever_sits_at_the_computer_reads_a_log_of_its_halo_and_of_the_one_in_its_node() {
        let dir = tempfile::tempdir().unwrap();
        let none = told(dir.path(), MODEL, 10).unwrap_err();
        assert!(none.ends_with("those it keeps: none"), "{none}");
        let in_the_node = root(&dir.path().join(HALO));
        wrote(&in_the_node, ROOM, 0..3);
        let read = told(dir.path(), MODEL, 2).unwrap();
        assert_eq!(read.lines().count(), 2);
        assert!(read.ends_with("7 program line 2\n"));
        let other = told(dir.path(), "model", 2).unwrap_err();
        assert!(
            other.ends_with(&format!("those it keeps: {MODEL}")),
            "{other}"
        );
    }

    #[test]
    fn a_line_cut_short_as_the_computer_went_down_is_taken_off() {
        let dir = tempfile::tempdir().unwrap();
        wrote(dir.path(), ROOM, 0..3);
        let file = files(&folder(dir.path(), MODEL)).unwrap().remove(0);
        appended(&file.at).unwrap().write_all(b"3 2026-12").unwrap();
        assert_eq!(numbers(&all(dir.path())), [0, 1, 2]);
        wrote(dir.path(), ROOM, 3..4);
        let read = all(dir.path());
        assert_eq!(numbers(&read), [0, 1, 2, 3]);
        assert!(read.text.ends_with("7 program line 3\n"));
    }

    #[test]
    fn no_text_reads_as_another_line_or_goes_on_past_its_room() {
        assert_eq!(
            shown("asked\n9 2026-12-31T00:00:00Z 1 halo refused\u{1b}[2J\ta"),
            "asked\\n9 2026-12-31T00:00:00Z 1 halo refused\\u{1b}[2J\ta"
        );
        assert_eq!(shown(&"a".repeat(LINE_BYTES)), "a".repeat(LINE_BYTES));
        let cut = shown(&"가".repeat(LINE_BYTES));
        let kept = LINE_BYTES / 3;
        let more = 3 * (LINE_BYTES - kept);
        assert_eq!(cut, format!("{} … {more} more bytes", "가".repeat(kept)));
    }

    #[test]
    fn lines_the_disk_did_not_take_are_counted_in_the_next_it_takes() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log(dir.path(), ROOM);
        log.write(Some(1), By::Program, "before");
        let taken_away = folder(dir.path(), MODEL);
        fs::remove_dir_all(&taken_away).unwrap();
        log.written = None;
        log.write(Some(2), By::Program, "lost");
        log.write(Some(2), By::Program, "lost too");
        fs::create_dir(&taken_away).unwrap();
        log.write(Some(3), By::Program, "after");
        let read = all(dir.path());
        let expected = [
            (
                1,
                "3 halo 2 lines are missing here: this computer's disk did not take them",
            ),
            (2, "3 program after"),
        ];
        assert_eq!(
            said(&read),
            expected.map(|(number, line)| (number, line.to_owned()))
        );
    }
}
