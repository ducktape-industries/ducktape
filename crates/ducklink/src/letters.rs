//! Bytes in the letters A to Z and the digits 2 to 7, five bits each, which a QR code writes short and
//! a person can read out.

const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn write(bytes: &[u8]) -> String {
    let mut letters = String::new();
    let (mut held, mut bits) = (0u32, 0u32);
    for byte in bytes {
        held = (held << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            letters.push(char::from(LETTERS[((held >> bits) & 31) as usize]));
        }
        held &= (1 << bits) - 1;
    }
    if bits > 0 {
        letters.push(char::from(LETTERS[((held << (5 - bits)) & 31) as usize]));
    }
    letters
}

/// The bytes, whatever the letters' case and wherever a hyphen, a space or a line's end stands
/// between them.
pub fn read(text: &str) -> Option<Vec<u8>> {
    let letters = text
        .chars()
        .filter(|letter| !matches!(letter, '-' | ' ' | '\n' | '\r'))
        .map(|letter| letter.to_ascii_uppercase());
    let mut bytes = Vec::new();
    let (mut held, mut bits) = (0u32, 0u32);
    for letter in letters {
        let value = LETTERS
            .iter()
            .position(|known| char::from(*known) == letter)? as u32;
        held = (held << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}
