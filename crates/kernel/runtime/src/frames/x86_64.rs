//! How a function opens on x86-64: `push %rbp; mov %rsp, %rbp; mov 8(%rdi), %r10;
//! mov limit(%r10), %r10; add $checked, %r10; cmp %rsp, %r10; ja trap`, with the last two also
//! before the `add` of a big frame.

const SET_UP: &[u8] = &[0x55, 0x48, 0x89, 0xe5];
const LOAD_CONTEXT: &[u8] = &[0x4c, 0x8b, 0x57];
const LOAD_LIMIT: &[u8] = &[0x4d, 0x8b, 0x52];
const ADD_BYTE: &[u8] = &[0x49, 0x83, 0xc2];
const ADD_WORD: &[u8] = &[0x49, 0x81, 0xc2];
const CHECK: &[u8] = &[0x4c, 0x3b, 0xd4, 0x0f, 0x87];
const TRAP_BYTES: usize = 4;

pub(super) fn checked(code: &[u8]) -> Option<u64> {
    let code = code.strip_prefix(SET_UP)?;
    let code = code.strip_prefix(LOAD_CONTEXT)?.get(1..)?;
    let code = code.strip_prefix(LOAD_LIMIT)?.get(1..)?;
    let code = match code.strip_prefix(CHECK) {
        Some(big) => big.get(TRAP_BYTES..)?,
        None => code,
    };
    let (added, code) = match code.strip_prefix(ADD_BYTE) {
        Some(code) => {
            let ([byte], code) = code.split_first_chunk()?;
            (i32::from(*byte as i8), code)
        }
        None => {
            let (word, code) = code.strip_prefix(ADD_WORD)?.split_first_chunk()?;
            (i32::from_le_bytes(*word), code)
        }
    };
    code.strip_prefix(CHECK)?;
    u64::try_from(added).ok()
}
