//! The native stack a run needs so that its count always ends it first, read from the compiled code,
//! where each function opens by checking that the stack holds its frame. A frame stands before it is
//! charged, so the one the count stops stands beside all that the units can pay for.
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
mod aarch64;
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
mod x86_64;

use wasmtime::Module;

use crate::depth::{Charges, DEPTH_UNITS};

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("a run's count holds above its stack only where the compiled frames can be read");

const WAY_INTO_THE_PROGRAM: u64 = 64 << 10;
const OPENING: usize = 64;

pub(crate) fn stack_needed(module: &Module, charges: &Charges) -> usize {
    needed(module.functions().map(|function| {
        let index = function.index.as_u32();
        let code = &module.text()[function.offset..function.offset + function.len];
        let Some(bytes) = frame(code) else {
            let opening = &code[..code.len().min(OPENING)];
            panic!("function {index} opens with no check of its stack: {opening:02x?}");
        };
        let charge = charges.of(index);
        (bytes, charge.expect("a compiled function has a charge"))
    }))
}

fn needed(functions: impl Iterator<Item = (u64, u32)>) -> usize {
    let units = u64::from(DEPTH_UNITS);
    let (mut paid_for, mut stopped) = (0, 0);
    for (bytes, charge) in functions {
        stopped = stopped.max(bytes);
        let can_be_paid_for = charge <= DEPTH_UNITS;
        if can_be_paid_for {
            paid_for = paid_for.max((bytes * units).div_ceil(u64::from(charge)));
        }
    }
    (paid_for + stopped + WAY_INTO_THE_PROGRAM) as usize
}

fn frame(code: &[u8]) -> Option<u64> {
    match cfg!(target_arch = "x86_64") {
        true => x86_64::checked(code),
        false => aarch64::checked(code),
    }
}

#[cfg(test)]
mod tests;
