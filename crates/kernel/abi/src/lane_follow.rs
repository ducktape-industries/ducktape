//! What an app signs as it follows a halo lane for the account seated in it, and the body it opens
//! the stream with. The words are under a namespace of their own and name the network, the lane, the
//! node and the ask, so whoever is handed them can use them for nothing else. The far end checks the
//! signature with `verify` and judges for itself what the key's account may hear.
use borsh::{BorshDeserialize, BorshSerialize};

pub const LANE_FOLLOW: &str = "ducktape/lane-follow/v1";

/// The body of a followed lane's stream: the ask as its view wrote it, and who asks.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Followed {
    pub ask: Vec<u8>,
    pub key: Vec<u8>,
    pub signature: Vec<u8>,
}

pub fn statement(network: &[u8], lane: &str, node: &[u8], ask: &[u8]) -> Vec<u8> {
    crate::encode(&(network, lane, node, ask))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_is_each_field_length_prefixed_in_order() {
        let mut want = vec![3, 0, 0, 0];
        want.extend(b"net");
        want.extend([1, 0, 0, 0]);
        want.extend(b"l");
        want.extend([2, 0, 0, 0, 8, 9]);
        want.extend([1, 0, 0, 0, 7]);
        assert_eq!(statement(b"net", "l", &[8, 9], &[7]), want);
    }
}
