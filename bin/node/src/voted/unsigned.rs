//! A Mac's node and halo carry the signature of whoever publishes them, which nobody else can make again:
//! two files of one program are held against each other without it.
use std::ops::Range;

const MACH_O_64: u32 = 0xfeed_facf;
const HEADER: usize = 32;
const LC_SEGMENT_64: u32 = 0x19;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const LINKEDIT: &[u8; 16] = b"__LINKEDIT\0\0\0\0\0\0";

/// How a file compares with the one built here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Beside {
    Same,
    /// The program is the same to the byte, and its code signature is another.
    Signed,
    Different,
}

impl Beside {
    pub fn word(self) -> &'static str {
        match self {
            Beside::Same => "same",
            Beside::Signed => "signed",
            Beside::Different => "different",
        }
    }
}

pub fn beside(built: &[u8], other: &[u8]) -> Beside {
    if built == other {
        return Beside::Same;
    }
    match (unsigned(built), unsigned(other)) {
        (Some(built), Some(other)) if built == other => Beside::Signed,
        _ => Beside::Different,
    }
}

pub fn is_of_a_mac(file: &[u8]) -> bool {
    word(file, 0) == Some(MACH_O_64)
}

/// `file` up to its code signature, with the three sizes that tell how long that is set to nothing. `None` where it is no
/// Mac program for one processor, or something other than its signature ends it.
fn unsigned(file: &[u8]) -> Option<Vec<u8>> {
    if !is_of_a_mac(file) {
        return None;
    }
    let (mut at, mut signature) = (HEADER, None);
    let mut sizes: Vec<Range<usize>> = Vec::new();
    for _ in 0..word(file, 16)? {
        let length = word(file, at + 4)? as usize;
        match word(file, at)? {
            LC_CODE_SIGNATURE => {
                let begins = word(file, at + 8)? as usize;
                signature = Some(begins..begins.checked_add(word(file, at + 12)? as usize)?);
                sizes.push(at + 12..at + 16);
            }
            LC_SEGMENT_64 if file.get(at + 8..at + 24)? == LINKEDIT => {
                sizes.extend([at + 32..at + 40, at + 48..at + 56]);
            }
            _ => {}
        }
        at = at.checked_add(length)?;
    }
    let signature = signature.filter(|signature| signature.end == file.len())?;
    let mut program = file.get(..signature.start)?.to_vec();
    for size in sizes {
        program.get_mut(size)?.fill(0);
    }
    Some(program)
}

fn word(file: &[u8], at: usize) -> Option<u32> {
    let bytes = file.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A Mac program that holds `code` and ends in `signature`, laid out as its linker and `codesign` do.
    pub fn program(code: &[u8], signature: &[u8]) -> Vec<u8> {
        let segment = |begins: u64, size: u64| {
            let mut segment = [LC_SEGMENT_64, 72].map(u32::to_le_bytes).concat();
            segment.extend(LINKEDIT);
            segment.extend(
                [begins, size.next_multiple_of(0x4000), begins, size]
                    .map(u64::to_le_bytes)
                    .concat(),
            );
            segment.extend([1_u32, 1, 0, 0].map(u32::to_le_bytes).concat());
            segment
        };
        let begins = HEADER + 72 + 16 + code.len();
        let mut file = [MACH_O_64, 0x0100_000c, 0, 2, 2, 88, 0, 0]
            .map(u32::to_le_bytes)
            .concat();
        file.extend(segment(
            (HEADER + 88) as u64,
            (code.len() + signature.len()) as u64,
        ));
        let signed = [LC_CODE_SIGNATURE, 16, begins as u32, signature.len() as u32];
        file.extend(signed.map(u32::to_le_bytes).concat());
        file.extend(code);
        file.extend(signature);
        file
    }

    #[test]
    fn a_program_under_another_signature_is_told_from_another_program() {
        let built = program(b"the code", b"a hash");
        let signed = program(b"the code", &[7; 0x5000]);
        assert_eq!(beside(&built, &built), Beside::Same);
        assert_eq!(beside(&built, &signed), Beside::Signed);
        let other = program(b"the c0de", &[7; 0x5000]);
        assert_eq!(beside(&built, &other), Beside::Different);
    }

    #[test]
    fn what_stands_outside_the_signature_is_part_of_the_program() {
        let built = program(b"the code", b"a hash");
        let mut longer = program(b"the code", &[7; 64]);
        longer.extend(b"more");
        assert_eq!(beside(&built, &longer), Beside::Different);
        let mut moved = program(b"the code", &[7; 64]);
        moved[24] = 1;
        assert_eq!(
            beside(&built, &moved),
            Beside::Different,
            "a flag of its header"
        );
    }

    #[test]
    fn a_file_that_is_no_mac_program_is_the_same_or_different_alone() {
        let built = program(b"the code", b"a hash");
        for other in [&b""[..], b"\x7fELF", &built[..40], &built[..HEADER + 72]] {
            assert_eq!(beside(&built, other), Beside::Different);
            assert_eq!(beside(other, other), Beside::Same);
        }
        let mut endless = built.clone();
        endless[16..20].fill(0xff);
        assert_eq!(beside(&built, &endless), Beside::Different);
    }
}
