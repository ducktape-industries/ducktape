//! How long a view waits for what. A leader may rest one block time before it proposes, so both the
//! leader timeout and the certification timeout a node is given count from the end of that rest.

use std::time::Duration;

use commonware_utils::NonZeroDuration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cadence {
    block_time: Duration,
    leader_timeout: Duration,
    certification_timeout: Duration,
    timeout_retry: Duration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timeouts {
    pub leader: Option<Duration>,
    pub certification: Option<Duration>,
    pub retry: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CadenceError {
    #[error("the block time must be above zero")]
    BlockTimeZero,
    #[error("the leader timeout must be above zero")]
    LeaderZero,
    #[error(
        "the certification timeout ({certification} ms) must exceed the leader timeout ({leader} ms)"
    )]
    CertificationNotAboveLeader { leader: u128, certification: u128 },
    #[error("the timeout retry must be above zero")]
    RetryZero,
    #[error(
        "the timeout retry ({retry} ms) must be below the skip timeout, the certification \
         timeout plus two block times ({skip} ms)"
    )]
    RetryNotBelowSkip { retry: u128, skip: u128 },
}

impl Timeouts {
    pub fn sound(self) -> Result<Timeouts, CadenceError> {
        let zero = Some(Duration::ZERO);
        if self.leader == zero {
            return Err(CadenceError::LeaderZero);
        }
        if self.retry == zero {
            return Err(CadenceError::RetryZero);
        }
        if let (Some(leader), Some(certification)) = (self.leader, self.certification) {
            above(leader, certification)?;
        }
        Ok(self)
    }
}

fn above(leader: Duration, certification: Duration) -> Result<(), CadenceError> {
    let certification_above_leader = certification > leader;
    if !certification_above_leader {
        return Err(CadenceError::CertificationNotAboveLeader {
            leader: leader.as_millis(),
            certification: certification.as_millis(),
        });
    }
    Ok(())
}

impl Cadence {
    pub fn fitting(
        block_time: Duration,
        timeouts: Timeouts,
    ) -> Result<(Cadence, Option<CadenceError>), CadenceError> {
        match Cadence::new(block_time, timeouts) {
            Ok(cadence) => Ok((cadence, None)),
            Err(unfit) => {
                let cadence = Cadence::new(block_time, Timeouts::default())?;
                Ok((cadence, Some(unfit)))
            }
        }
    }

    pub fn new(block_time: Duration, timeouts: Timeouts) -> Result<Cadence, CadenceError> {
        if block_time == Duration::ZERO {
            return Err(CadenceError::BlockTimeZero);
        }
        let timeouts = timeouts.sound()?;
        let leader = timeouts.leader.unwrap_or(block_time);
        let certification = timeouts.certification.unwrap_or(block_time * 30);
        let retry = timeouts.retry.unwrap_or(block_time * 2);
        above(leader, certification)?;
        let cadence = Cadence {
            block_time,
            leader_timeout: block_time + leader,
            certification_timeout: block_time + certification,
            timeout_retry: retry,
        };
        let retry_below_skip = retry < cadence.skip_timeout();
        if !retry_below_skip {
            return Err(CadenceError::RetryNotBelowSkip {
                retry: retry.as_millis(),
                skip: cadence.skip_timeout().as_millis(),
            });
        }
        Ok(cadence)
    }

    pub fn block_time_ms(self) -> u64 {
        self.block_time.as_millis() as u64
    }

    pub fn leader_timeout(self) -> Duration {
        self.leader_timeout
    }

    pub fn certification_timeout(self) -> Duration {
        self.certification_timeout
    }

    pub fn timeout_retry(self) -> Duration {
        self.timeout_retry
    }

    pub fn skip_timeout(self) -> Duration {
        self.certification_timeout + self.block_time
    }

    pub fn fetch_timeout(self) -> NonZeroDuration {
        NonZeroDuration::new(self.block_time).expect("a cadence's block time is validated")
    }
}

#[cfg(test)]
mod tests;
