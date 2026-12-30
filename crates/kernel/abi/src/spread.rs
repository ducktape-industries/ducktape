//! How many values were how large, beside the sum and the count an average is made of, so that a few
//! large ones show where the average is fine. Whoever counts and whoever reads take a bucket's reach
//! from here, in whole numbers alone, so every build of either agrees.
//!
//! Bucket 0 holds the values of at most 1, and bucket `n` those of at most 2^(n/8) that bucket `n - 1`
//! does not. So a value read back from its bucket is off by less than a tenth, whatever its size.
//! These are the buckets of a Prometheus native histogram of schema 3 by the same number, and those of an
//! OpenTelemetry exponential histogram of scale 3 by the number before.
use std::time::Duration;

use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

/// 2^(63 + n/8) for `n` from 0 to 7, each rounded down.
const EIGHTHS: [u64; 8] = [
    0x8000_0000_0000_0000,
    0x8b95_c1e3_ea8b_d6e6,
    0x9837_f051_8db8_a96f,
    0xa5fe_d6a9_b151_38ea,
    0xb504_f333_f9de_6484,
    0xc567_2a11_5506_dadd,
    0xd744_fcca_d69d_6af4,
    0xeac0_c6e7_dd24_392e,
];

/// The buckets that hold any value, in ascending order, each with how many it holds. Its counts add up
/// to the count it stands beside; one from before there was a spread to tell holds none.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Spread(Vec<(u16, u64)>);

impl Spread {
    pub fn count(&mut self, value: u64) {
        self.hold(bucket_of(value), 1);
    }

    /// Counts a duration, in whole microseconds.
    pub fn took(&mut self, took: Duration) {
        self.count(u64::try_from(took.as_micros()).unwrap_or(u64::MAX));
    }

    pub fn add(&mut self, other: &Spread) {
        for (bucket, held) in &other.0 {
            self.hold(*bucket, *held);
        }
    }

    pub fn buckets(&self) -> &[(u16, u64)] {
        &self.0
    }

    fn hold(&mut self, bucket: u16, more: u64) {
        match self.0.binary_search_by_key(&bucket, |(bucket, _)| *bucket) {
            Ok(at) => self.0[at].1 += more,
            Err(at) => self.0.insert(at, (bucket, more)),
        }
    }
}

pub fn bucket_of(value: u64) -> u16 {
    let value = value.max(1);
    let doublings = value.ilog2();
    let scaled = value << (63 - doublings);
    let passed = EIGHTHS.iter().filter(|eighth| **eighth < scaled).count();
    doublings as u16 * 8 + passed as u16
}

/// The largest value a bucket holds.
pub fn most_in(bucket: u16) -> u64 {
    let (doublings, eighth) = (u32::from(bucket / 8), usize::from(bucket % 8));
    let down = 63u32.checked_sub(doublings);
    down.map_or(u64::MAX, |down| EIGHTHS[eighth] >> down)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_falls_in_the_first_bucket_that_reaches_it() {
        let around = |value: u64| [value - 1, value, value.saturating_add(1)];
        let doubled = (1..64).flat_map(|doublings| around(1 << doublings));
        let eighths = EIGHTHS.into_iter().flat_map(around);
        let values = (1..5_000).chain(doubled).chain(eighths).chain([u64::MAX]);
        for value in values {
            let at = bucket_of(value);
            assert!(value <= most_in(at), "{value} is past bucket {at}");
            let is_first = at == 0 || value > most_in(at - 1);
            assert!(is_first, "{value} is before bucket {at}");
        }
        let known = [
            (0, 0),
            (1, 0),
            (2, 8),
            (1_000, 80),
            (1_025, 81),
            (8_000_000, 184),
        ];
        assert_eq!(known.map(|(value, _)| (value, bucket_of(value))), known);
    }

    #[test]
    fn a_spread_holds_each_value_once_and_adds_up_by_bucket() {
        let of = |values: &[u64]| {
            let mut spread = Spread::default();
            values.iter().for_each(|value| spread.count(*value));
            spread
        };
        let mut both = of(&[1_000, 3, 1_000]);
        assert_eq!(both.buckets(), [(13, 1), (80, 2)]);
        both.add(&of(&[2, 1_020]));
        assert_eq!(both, of(&[2, 3, 1_000, 1_000, 1_020]));
        assert_eq!(both.buckets(), [(8, 1), (13, 1), (80, 3)]);
        let mut took = Spread::default();
        took.took(Duration::from_millis(1));
        assert_eq!(took, of(&[1_000]));
    }
}
