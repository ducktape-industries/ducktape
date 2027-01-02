//! What a placed program asks of its host, once what it was given lets it. A run answers nothing else, so no ask
//! reaches this computer past that judgement.
use abi::asks::{Asked, Within};
use abi::role::halo::{Capability, Given, LANE, LaneAsk, PROCESS, ProcessAsk, WORKDIR, WorkdirAsk};
use abi::{Refusal, reason};

/// An ask that [`Admitted::by`] alone makes: its target and what it says.
pub(in crate::placed) struct Admitted {
    target: String,
    payload: Vec<u8>,
}

impl Admitted {
    pub(super) fn by(given: &Given, target: String, payload: Vec<u8>) -> Result<Self, Refusal> {
        judged(given, &target, &payload)?;
        Ok(Self { target, payload })
    }

    #[cfg(test)]
    pub(in crate::placed) fn for_test(target: &str, payload: Vec<u8>) -> Self {
        let target = target.to_owned();
        Self { target, payload }
    }

    pub(in crate::placed) fn target(&self) -> &str {
        &self.target
    }

    pub(in crate::placed) fn payload(&self) -> &[u8] {
        &self.payload
    }
}

fn granted(given: &Given, any: &[Capability]) -> Result<(), Refusal> {
    let held = any.iter().any(|capability| given.has(*capability));
    if held {
        return Ok(());
    }
    let names: Vec<&str> = any.iter().map(|capability| capability.as_str()).collect();
    Err(Refusal::new(
        reason::UNAUTHORIZED,
        format!("the placement grants no {}", names.join(" or ")),
    ))
}

/// Whether a program given this may ask it: what the ask's line in `abi::asks` lies within beside its powers is
/// judged where it is answered.
fn judged(given: &Given, ask: &str, payload: &[u8]) -> Result<(), Refusal> {
    let line = Asked::of(ask, payload).ok_or_else(|| unlisted(ask, payload))?;
    (line.needs.iter()).try_for_each(|any| granted(given, any))?;
    match line.within {
        Within::Address if leads_abroad(&abi::decode(payload)?) => {
            granted(given, &[Capability::Abroad])
        }
        _ => Ok(()),
    }
}

/// Whether a lane's ask leads to a computer outside the network, which is told where this one is.
pub(super) fn leads_abroad(ask: &LaneAsk) -> bool {
    matches!(
        ask,
        LaneAsk::Open { at: Some(_), .. } | LaneAsk::Keep { .. }
    )
}

/// Why an ask `abi::asks` has no line for is not answered: where a kind of ask has variants, that it reads as none.
pub(super) fn unlisted(ask: &str, payload: &[u8]) -> Refusal {
    let unread = match ask {
        PROCESS => abi::decode::<ProcessAsk>(payload).err(),
        WORKDIR => abi::decode::<WorkdirAsk>(payload).err(),
        LANE => abi::decode::<LaneAsk>(payload).err(),
        _ => None,
    };
    unread.unwrap_or_else(|| {
        Refusal::new(
            reason::UNSUPPORTED,
            format!("a placed program's host serves no {ask}"),
        )
    })
}
