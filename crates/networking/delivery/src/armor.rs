//! The age ASCII armor (age-encryption.org/v1, ARMOR): a file as strict PEM, standard base64 at
//! 64 columns between its BEGIN and END lines, so it travels as text and the age CLI reads it.
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::Refused;

const BEGIN: &str = "-----BEGIN AGE ENCRYPTED FILE-----";
const END: &str = "-----END AGE ENCRYPTED FILE-----";
const COLUMNS: usize = 64;

pub fn armor(file: &[u8]) -> String {
    let encoded = STANDARD.encode(file);
    let mut text = String::with_capacity(
        encoded.len() + encoded.len() / COLUMNS + BEGIN.len() + END.len() + 3,
    );
    text.push_str(BEGIN);
    text.push('\n');
    for line in encoded.as_bytes().chunks(COLUMNS) {
        text.push_str(std::str::from_utf8(line).unwrap_or_default());
        text.push('\n');
    }
    text.push_str(END);
    text.push('\n');
    text
}

pub fn is_armored(text: &str) -> bool {
    text.trim_start().starts_with(BEGIN)
}

pub fn dearmor(text: &str) -> Result<Vec<u8>, Refused> {
    let mut lines = text
        .trim()
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    if lines.next() != Some(BEGIN) {
        return Err(Refused::Unarmored);
    }
    let body: Vec<&str> = lines.collect();
    let Some((last, encoded)) = body.split_last() else {
        return Err(Refused::Unarmored);
    };
    if *last != END {
        return Err(Refused::Unarmored);
    }
    let Some((final_line, full)) = encoded.split_last() else {
        return Err(Refused::Unarmored);
    };
    let full_width = full.iter().all(|line| line.len() == COLUMNS);
    let final_fits = !final_line.is_empty() & (final_line.len() <= COLUMNS);
    if !(full_width & final_fits) {
        return Err(Refused::Unarmored);
    }
    STANDARD
        .decode(encoded.concat())
        .map_err(|_| Refused::Unarmored)
}

#[cfg(test)]
mod tests;
