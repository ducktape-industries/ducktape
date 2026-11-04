//! age v1 files (age-encryption.org/v1) to X25519 recipients, binary form: a header of one X25519
//! stanza per recipient and its HMAC, then the 64 KiB ChaCha20-Poly1305 STREAM payload. It draws no
//! randomness: the caller passes the file key, each stanza's ephemeral secret and the payload nonce.
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{KEY, Refused};

pub const FILE_KEY: usize = 16;
pub const PAYLOAD_NONCE: usize = 16;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const COLUMNS: usize = 64;
const VERSION: &[u8] = b"age-encryption.org/v1";
const X25519_INFO: &[u8] = b"age-encryption.org/v1/X25519";
const X25519_STANZA: &[u8] = b"X25519";
const MAC_MARK: &[u8] = b"---";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recipient {
    pub key: [u8; KEY],
    pub ephemeral_secret: [u8; KEY],
}

struct Stanza {
    arguments: Vec<Vec<u8>>,
    body: Vec<u8>,
}

struct Header {
    stanzas: Vec<Stanza>,
    mac: Vec<u8>,
    mac_input_end: usize,
    payload_start: usize,
}

fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    (Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, &mut out))
        .expect("32 bytes is one HKDF-SHA256 block");
    out
}

fn hmac(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let (tag, _) = Hkdf::<Sha256>::extract(Some(key), message);
    tag.into()
}

fn cipher(key: &[u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&Key::from(*key))
}

fn stream_nonce(counter: u64, is_last: bool) -> Nonce {
    let mut nonce = [0u8; 12];
    nonce[3..11].copy_from_slice(&counter.to_be_bytes());
    nonce[11] = u8::from(is_last);
    Nonce::from(nonce)
}

fn encoded_lines(bytes: &[u8]) -> Vec<u8> {
    let text = STANDARD_NO_PAD.encode(bytes);
    let mut out = Vec::new();
    for line in text.as_bytes().chunks(COLUMNS) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    let last_line_is_full = text.len().is_multiple_of(COLUMNS);
    if last_line_is_full {
        out.push(b'\n');
    }
    out
}

fn decoded(text: &[u8]) -> Result<Vec<u8>, Refused> {
    STANDARD_NO_PAD
        .decode(text)
        .map_err(|_| Refused::Unopenable)
}

fn wrapped(recipient: &Recipient, file_key: &[u8; FILE_KEY]) -> Result<Vec<u8>, Refused> {
    let ephemeral = StaticSecret::from(recipient.ephemeral_secret);
    let share = PublicKey::from(&ephemeral).to_bytes();
    let shared = ephemeral.diffie_hellman(&PublicKey::from(recipient.key));
    if !shared.was_contributory() {
        return Err(Refused::LowOrderKey);
    }
    let salt = [share, recipient.key].concat();
    let wrap_key = hkdf(shared.as_bytes(), &salt, X25519_INFO);
    let body = (cipher(&wrap_key).encrypt(&Nonce::from([0u8; 12]), file_key.as_slice()))
        .map_err(|_| Refused::TooLong)?;
    let mut stanza = b"-> X25519 ".to_vec();
    stanza.extend_from_slice(STANDARD_NO_PAD.encode(share).as_bytes());
    stanza.push(b'\n');
    stanza.extend(encoded_lines(&body));
    Ok(stanza)
}

pub fn seal(
    recipients: &[Recipient],
    file_key: &[u8; FILE_KEY],
    payload_nonce: &[u8; PAYLOAD_NONCE],
    plaintext: &[u8],
) -> Result<Vec<u8>, Refused> {
    if recipients.is_empty() {
        return Err(Refused::NoRecipient);
    }
    let mut file = VERSION.to_vec();
    file.push(b'\n');
    for recipient in recipients {
        file.extend(wrapped(recipient, file_key)?);
    }
    file.extend_from_slice(MAC_MARK);
    let mac = hmac(&hkdf(file_key, &[], b"header"), &file);
    file.push(b' ');
    file.extend_from_slice(STANDARD_NO_PAD.encode(mac).as_bytes());
    file.push(b'\n');
    file.extend_from_slice(payload_nonce);
    let payload = cipher(&hkdf(file_key, payload_nonce, b"payload"));
    let pieces: Vec<&[u8]> = match plaintext.is_empty() {
        true => vec![plaintext],
        false => plaintext.chunks(CHUNK).collect(),
    };
    let last = pieces.len() - 1;
    for (index, piece) in pieces.into_iter().enumerate() {
        let nonce = stream_nonce(index as u64, index == last);
        file.extend((payload.encrypt(&nonce, piece)).map_err(|_| Refused::TooLong)?);
    }
    Ok(file)
}

fn line<'a>(file: &'a [u8], at: &mut usize) -> Result<&'a [u8], Refused> {
    let rest = file.get(*at..).ok_or(Refused::Unopenable)?;
    let end = (rest.iter().position(|byte| *byte == b'\n')).ok_or(Refused::Unopenable)?;
    *at += end + 1;
    Ok(&rest[..end])
}

fn header(file: &[u8]) -> Result<Header, Refused> {
    let mut at = 0;
    if line(file, &mut at)? != VERSION {
        return Err(Refused::Unopenable);
    }
    let mut stanzas = Vec::new();
    loop {
        let start = at;
        let text = line(file, &mut at)?;
        if let Some(mac) = text.strip_prefix(b"--- ") {
            return Ok(Header {
                stanzas,
                mac: decoded(mac)?,
                mac_input_end: start + MAC_MARK.len(),
                payload_start: at,
            });
        }
        let arguments = text.strip_prefix(b"-> ").ok_or(Refused::Unopenable)?;
        let mut body = Vec::new();
        loop {
            let body_line = line(file, &mut at)?;
            if body_line.len() > COLUMNS {
                return Err(Refused::Unopenable);
            }
            body.extend_from_slice(body_line);
            if body_line.len() < COLUMNS {
                break;
            }
        }
        stanzas.push(Stanza {
            arguments: arguments
                .split(|byte| *byte == b' ')
                .map(<[u8]>::to_vec)
                .collect(),
            body: decoded(&body)?,
        });
    }
}

fn unwrapped(identity: &[u8; KEY], stanza: &Stanza) -> Option<[u8; FILE_KEY]> {
    let [kind, share] = stanza.arguments.as_slice() else {
        return None;
    };
    if kind.as_slice() != X25519_STANZA {
        return None;
    }
    let share: [u8; KEY] = decoded(share).ok()?.try_into().ok()?;
    let secret = StaticSecret::from(*identity);
    let shared = secret.diffie_hellman(&PublicKey::from(share));
    if !shared.was_contributory() {
        return None;
    }
    let salt = [share, PublicKey::from(&secret).to_bytes()].concat();
    let wrap_key = hkdf(shared.as_bytes(), &salt, X25519_INFO);
    let file_key = cipher(&wrap_key).decrypt(&Nonce::from([0u8; 12]), stanza.body.as_slice());
    file_key.ok()?.try_into().ok()
}

fn same(left: &[u8], right: &[u8]) -> bool {
    let same_length = left.len() == right.len();
    let difference = (left.iter().zip(right)).fold(0u8, |seen, (a, b)| seen | (a ^ b));
    same_length & (difference == 0)
}

pub fn open(identity: &[u8; KEY], file: &[u8]) -> Result<Vec<u8>, Refused> {
    let header = header(file)?;
    let file_key = (header.stanzas.iter())
        .find_map(|stanza| unwrapped(identity, stanza))
        .ok_or(Refused::Unopenable)?;
    let mac = hmac(
        &hkdf(&file_key, &[], b"header"),
        &file[..header.mac_input_end],
    );
    if !same(&mac, &header.mac) {
        return Err(Refused::Unopenable);
    }
    let (payload_nonce, mut rest) = (file[header.payload_start..].split_at_checked(PAYLOAD_NONCE))
        .ok_or(Refused::Unopenable)?;
    let payload = cipher(&hkdf(&file_key, payload_nonce, b"payload"));
    let mut plaintext = Vec::new();
    let mut counter = 0u64;
    loop {
        let (chunk, after) = rest.split_at(rest.len().min(CHUNK + TAG));
        let is_last = after.is_empty();
        let opened = (payload.decrypt(&stream_nonce(counter, is_last), chunk))
            .map_err(|_| Refused::Unopenable)?;
        let is_empty_after_the_first = opened.is_empty() & (counter > 0);
        if is_empty_after_the_first {
            return Err(Refused::Unopenable);
        }
        plaintext.extend(opened);
        if is_last {
            return Ok(plaintext);
        }
        rest = after;
        counter += 1;
    }
}
