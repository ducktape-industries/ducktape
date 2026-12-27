//! A value typed or pasted on a terminal, unseen, up to Enter. It is read key by key: a terminal that
//! gathers the line itself holds 1 KB of it on a Mac and 4 KB on Linux, and drops the rest unsaid.
use std::io::{BufRead, Stdin};

use rustix::termios::{
    LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr,
};

use crate::Sentence as _;

const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;
const CLEAR: u8 = 0x15;

pub(crate) fn unseen(terminal: &Stdin, prompt: &str) -> Result<Vec<u8>, String> {
    let before = tcgetattr(terminal).sentence()?;
    eprint!("{prompt}: ");
    tcsetattr(terminal, OptionalActions::Flush, &key_by_key(&before)).sentence()?;
    let typed = line(terminal.lock());
    tcsetattr(terminal, OptionalActions::Flush, &before).sentence()?;
    eprintln!();
    typed
}

fn key_by_key(before: &Termios) -> Termios {
    let mut keys = before.clone();
    keys.local_modes
        .remove(LocalModes::ICANON | LocalModes::ECHO);
    keys.special_codes[SpecialCodeIndex::VMIN] = 1;
    keys.special_codes[SpecialCodeIndex::VTIME] = 0;
    keys
}

fn line(mut terminal: impl BufRead) -> Result<Vec<u8>, String> {
    let mut value = Vec::new();
    loop {
        let came = terminal.fill_buf().sentence()?.to_vec();
        terminal.consume(came.len());
        if came.is_empty() {
            return Err("the terminal closed before Enter".to_owned());
        }
        for (at, key) in came.iter().enumerate() {
            match *key {
                b'\r' | b'\n' => return one_line(value, &came[at..]),
                BACKSPACE | DELETE => take_back(&mut value),
                CLEAR => value.clear(),
                b'\t' => value.push(b'\t'),
                key if key.is_ascii_control() => {
                    return Err("a key that types nothing was pressed: once more, or give the value on stdin".to_owned());
                }
                key => value.push(key),
            }
        }
    }
}

fn one_line(value: Vec<u8>, after: &[u8]) -> Result<Vec<u8>, String> {
    let ends = after.iter().all(|key| matches!(key, b'\r' | b'\n'));
    match ends {
        true => Ok(value),
        false => Err("a value of several lines goes on stdin, from its file".to_owned()),
    }
}

fn take_back(value: &mut Vec<u8>) {
    let starts_a_letter = |byte: &u8| byte & 0xC0 != 0x80;
    let letter = value.iter().rposition(starts_a_letter);
    value.truncate(letter.unwrap_or(0));
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::line;

    #[test]
    fn a_line_longer_than_a_terminal_gathers_is_read_whole() {
        let long = "k".repeat(20_000);
        let pasted = format!("{long}\n");
        let read = line(BufReader::with_capacity(1024, pasted.as_bytes()));
        assert_eq!(read, Ok(long.into_bytes()));
    }

    #[test]
    fn what_is_taken_back_is_gone_a_letter_at_a_time() {
        assert_eq!(line(&b"tokem\x7fn\r"[..]), Ok(b"token".to_vec()));
        assert_eq!(line("비번\x08\n".as_bytes()), Ok("비".into()));
        assert_eq!(line(&b"wrong\x15right\n"[..]), Ok(b"right".to_vec()));
        assert_eq!(line(&b"\x7f\x7fa\n"[..]), Ok(b"a".to_vec()));
    }

    #[test]
    fn a_value_that_would_be_sealed_otherwise_than_it_was_meant_is_refused() {
        assert_eq!(line(&b"token\r\n"[..]), Ok(b"token".to_vec()));
        for keys in [&b"-----BEGIN\nMIIE\n"[..], b"tok\x1b[Den\n", b"tok"] {
            assert!(line(keys).is_err());
        }
    }
}
