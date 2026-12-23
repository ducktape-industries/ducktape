//! `$bulk`: the ops one signer means as one act, run in order on one frame and kept all or none.
//! A step's fills write an earlier step's whole output into its payload before it runs; the
//! receipt's `nested` holds each step that ran, so a refused bulk's step is the last of them.

use crate::{
    BorshDeserialize, BorshSchema, BorshSerialize, KERNEL_NAMES, ProgramId, Refusal, reason,
};

pub const PROGRAM: &str = "$bulk";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Bulk {
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Step {
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub fills: Vec<Fill>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Fill {
    pub step: u32,
    pub len: u32,
    pub at: u32,
}

pub fn payload(step: &Step, outputs: &[Vec<u8>]) -> Result<Vec<u8>, Refusal> {
    let index = outputs.len();
    if KERNEL_NAMES
        .iter()
        .any(|(kernel, _)| *kernel == step.target)
    {
        return Err(invalid(format!(
            "step {index} names the kernel's {}, which a bulk does not reach",
            step.target
        )));
    }
    let mut payload = step.payload.clone();
    for fill in &step.fills {
        let Some(output) = outputs.get(fill.step as usize) else {
            return Err(invalid(format!(
                "step {index} fills from step {}, which does not run before it",
                fill.step
            )));
        };
        if output.len() != fill.len as usize {
            return Err(invalid(format!(
                "step {} answered {} bytes where step {index} fills {}",
                fill.step,
                output.len(),
                fill.len
            )));
        }
        let at = fill.at as usize;
        let Some(slot) = at
            .checked_add(output.len())
            .and_then(|end| payload.get_mut(at..end))
        else {
            return Err(invalid(format!(
                "step {index} fills {} bytes at {at}, past its {}-byte payload",
                fill.len,
                step.payload.len()
            )));
        };
        slot.copy_from_slice(output);
    }
    Ok(payload)
}

fn invalid(sentence: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, sentence)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(target: &str, payload: &[u8], fills: Vec<Fill>) -> Step {
        Step {
            target: target.to_owned(),
            payload: payload.to_vec(),
            fills,
        }
    }

    #[test]
    fn a_fill_writes_the_earlier_output_whole_at_its_offset() {
        let fill = Fill {
            step: 0,
            len: 3,
            at: 1,
        };
        let filled = payload(
            &step("identity", &[9, 0, 0, 0, 7], vec![fill]),
            &[vec![1, 2, 3]],
        );
        assert_eq!(filled, Ok(vec![9, 1, 2, 3, 7]));
    }

    #[test]
    fn a_fill_is_refused_unless_its_step_ran_before_and_its_output_fits_where_it_says() {
        let earlier = [vec![1, 2, 3]];
        let refused = |fill: Fill| {
            payload(&step("identity", &[0; 4], vec![fill]), &earlier)
                .unwrap_err()
                .reason
        };
        let later = Fill {
            step: 1,
            len: 3,
            at: 0,
        };
        let short = Fill {
            step: 0,
            len: 2,
            at: 0,
        };
        let over = Fill {
            step: 0,
            len: 3,
            at: 2,
        };
        let far = Fill {
            step: 0,
            len: 3,
            at: u32::MAX,
        };
        for fill in [later, short, over, far] {
            assert_eq!(refused(fill), reason::INVALID_INPUT, "{fill:?}");
        }
    }

    #[test]
    fn no_step_reaches_a_kernel_name() {
        for (kernel, _) in KERNEL_NAMES {
            let refused = payload(&step(kernel, &[], Vec::new()), &[]).unwrap_err();
            assert_eq!(refused.reason, reason::INVALID_INPUT, "{kernel}");
        }
    }
}
