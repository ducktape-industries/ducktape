//! How a function opens on aarch64: `stp x29, x30, [sp, #-16]!; mov x29, sp; ldur x16, [x2, #8];
//! ldur x16, [x16, #limit]; add x16, x16, checked; cmp sp, x16; b.lo trap`, with the last two also
//! before the `add` of a big frame, and a hint first where the system has return addresses signed.

/// An instruction, and the bits of it that hold a number.
type Form = (u32, u32);

const HINT: Form = (0xd503_201f, 0x0000_0fe0);
const PUSH_FRAME: Form = (0xa9bf_7bfd, 0);
const SET_FRAME: Form = (0x9100_03fd, 0);
const LOAD_CONTEXT: Form = (0xf840_0050, 0x001f_f000);
const LOAD_LIMIT: Form = (0xf840_0210, 0x001f_f000);
const ADD_NUMBER: Form = (0x9100_0210, 0x003f_fc00);
const ADD_THOUSANDS: Form = (0x9140_0210, 0x003f_fc00);
const ADD_X17: Form = (0x8b31_6210, 0);
const X17_ONE_HALF: Form = (0xd280_0011, 0x007f_ffe0);
const X17_LOW_HALF: Form = (0x5280_0011, 0x001f_ffe0);
const X17_HIGH_HALF: Form = (0x72a0_0011, 0x001f_ffe0);
const X17_ONES: Form = (0xb240_03f1, 0x003f_fc00);
const COMPARE: Form = (0xeb30_63ff, 0);
const TRAP_BELOW: Form = (0x5400_0003, 0x00ff_ffe0);

struct Instructions<'c>(&'c [u8]);

impl Instructions<'_> {
    fn take(&mut self, (instruction, numbers): Form) -> Option<u32> {
        let (word, rest) = self.0.split_first_chunk()?;
        let word = u32::from_le_bytes(*word);
        let is_the_form = word & !numbers == instruction;
        is_the_form.then(|| {
            self.0 = rest;
            (word & numbers) >> numbers.trailing_zeros().min(31)
        })
    }

    fn check(&mut self) -> Option<u32> {
        self.take(COMPARE)?;
        self.take(TRAP_BELOW)
    }

    fn added(&mut self) -> Option<u64> {
        if let Some(number) = self.take(ADD_NUMBER) {
            return Some(number.into());
        }
        if let Some(thousands) = self.take(ADD_THOUSANDS) {
            return Some(u64::from(thousands) << 12);
        }
        let x17 = self.x17()?;
        self.take(ADD_X17)?;
        Some(x17)
    }

    fn x17(&mut self) -> Option<u64> {
        if let Some(half) = self.take(X17_ONE_HALF) {
            return Some(u64::from(half & 0xffff) << (16 * (half >> 16)));
        }
        if let Some(low) = self.take(X17_LOW_HALF) {
            let high = self.take(X17_HIGH_HALF)?;
            return Some(u64::from(high << 16 | low));
        }
        let ones = self.take(X17_ONES)?;
        let (rotated, last) = (ones >> 6, ones & 0x3f);
        Some((u64::MAX >> (63 - last)).rotate_right(rotated))
    }
}

pub(super) fn checked(code: &[u8]) -> Option<u64> {
    let mut code = Instructions(code);
    let _signed = code.take(HINT);
    for form in [PUSH_FRAME, SET_FRAME, LOAD_CONTEXT, LOAD_LIMIT] {
        code.take(form)?;
    }
    let _big = code.check();
    let added = code.added()?;
    code.check()?;
    Some(added)
}
