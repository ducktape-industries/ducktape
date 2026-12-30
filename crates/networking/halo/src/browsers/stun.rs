//! What halo itself reads of STUN (RFC 8489): whom a request is for and which request an answer is to.
//! The rest of it is str0m's.

const HEAD: usize = 20;
const USERNAME: u16 = 0x0006;

/// The number that ties an answer to its request.
pub(super) type Number = [u8; 12];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stun {
    Request,
    Answer,
}

impl Stun {
    /// None for what is no STUN, which is a browser's DTLS.
    pub(super) fn of(packet: &[u8]) -> Option<Stun> {
        match packet {
            [0, 1, ..] => Some(Stun::Request),
            [0..=3, ..] => Some(Stun::Answer),
            _ => None,
        }
    }
}

pub(super) fn number(packet: &[u8]) -> Option<Number> {
    packet.get(8..HEAD)?.try_into().ok()
}

/// Whom a request is for: the first half of its username, which is the name the answer gave.
pub(super) fn name_in(packet: &[u8]) -> Option<&str> {
    let mut rest = packet.get(HEAD..)?;
    loop {
        let (head, after) = rest.split_at_checked(4)?;
        let kind = u16::from_be_bytes([head[0], head[1]]);
        let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let value = after.get(..length)?;
        if kind == USERNAME {
            return std::str::from_utf8(value).ok()?.split(':').next();
        }
        rest = after.get(length.next_multiple_of(4)..)?;
    }
}

/// The name that checks to whoever wrote this answer bear (RFC 8839, 5.4).
pub(crate) fn name_given(answer: &str) -> Option<&str> {
    answer
        .lines()
        .find_map(|line| line.strip_prefix("a=ice-ufrag:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_whom_it_is_for() {
        let mut packet = vec![0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42];
        packet.extend_from_slice(b"twelve bytes");
        assert_eq!(name_in(&packet), None);
        packet.extend_from_slice(&[0, 0x24, 0, 4, 1, 2, 3, 4]);
        packet.extend_from_slice(&[0, 6, 0, 9]);
        packet.extend_from_slice(b"mina:hers\0\0\0");
        assert_eq!(name_in(&packet), Some("mina"));
        packet.truncate(packet.len() - 6);
        assert_eq!(name_in(&packet), None);
    }

    #[test]
    fn an_answer_gives_the_name_that_checks_bear() {
        assert_eq!(name_given("v=0\r\na=ice-ufrag:mina\r\n"), Some("mina"));
        assert_eq!(name_given("v=0\r\n"), None);
    }
}
