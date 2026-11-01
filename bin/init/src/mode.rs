//! The machine's mode, from /state/mode: server, the default when the file is absent, or desktop.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What the machine runs besides its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The node alone, with no display.
    Server,
    /// The node and a desktop session on the display.
    Desktop,
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mode::Server => formatter.write_str("server"),
            Mode::Desktop => formatter.write_str("desktop"),
        }
    }
}

fn path() -> PathBuf {
    Path::new(crate::STATE_MOUNT).join("mode")
}

pub fn read() -> io::Result<Mode> {
    match fs::read_to_string(path()) {
        Ok(text) => parse(text.trim()),
        Err(error) => absent_or(error),
    }
}

fn absent_or(error: io::Error) -> io::Result<Mode> {
    let absent = error.kind() == io::ErrorKind::NotFound;
    match absent {
        true => Ok(Mode::Server),
        false => Err(error),
    }
}

fn parse(word: &str) -> io::Result<Mode> {
    match word {
        "server" => Ok(Mode::Server),
        "desktop" => Ok(Mode::Desktop),
        other => {
            let refused = format!(
                "{} says {other:?}; it takes server or desktop",
                path().display()
            );
            Err(io::Error::new(io::ErrorKind::InvalidData, refused))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_reads_by_its_name() {
        assert_eq!(parse("server").ok(), Some(Mode::Server));
        assert_eq!(parse("desktop").ok(), Some(Mode::Desktop));
    }

    #[test]
    fn another_word_is_refused() {
        assert!(parse("kiosk").is_err());
    }

    #[test]
    fn no_file_is_server_mode() {
        let absent = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(absent_or(absent).ok(), Some(Mode::Server));
    }
}
