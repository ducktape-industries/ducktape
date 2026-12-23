//! A link's stated delivery: what the peer lets this side send, what waits for its credit, and
//! what this side owes the peer.

use crate::{Channel, Fate, Link, Refusal, Token, authenticated::data::EncodedData};
use commonware_cryptography::PublicKey;
use std::collections::{BTreeMap, VecDeque};
use thiserror::Error;

/// The peer holds back credit for more than a burst of stated messages.
#[derive(Debug, Error)]
#[error("peer held back credit for more than a burst")]
pub struct HeldBack;

/// What happens to a link's stated delivery.
pub(super) enum Event {
    /// The router handed a stated message for the peer.
    Stated { token: Token, data: EncodedData },
    /// The peer lets this side send `amount` more on `channel`.
    PeerCredit { channel: Channel, amount: u64 },
    /// The peer did not take the stated message `token`.
    PeerRefused { channel: Channel, token: Token },
    /// A reader here took one of the peer's stated messages off `channel`.
    Returned(Channel),
    /// A reader here did not take the peer's stated message `token`.
    Refuse { channel: Channel, token: Token },
    /// This node grants credit from now on.
    Activated,
}

/// A frame the link writes for its stated delivery.
pub(super) enum Frame {
    Data(EncodedData),
    Credit { channel: Channel, amount: u64 },
    Refused { channel: Channel, token: Token },
}

/// What the link does about an event, in order.
pub(super) enum Step<P: PublicKey> {
    Write(Frame),
    Tell {
        channel: Channel,
        fate: Fate<P>,
    },
    /// The peer granted credit on `channel`: `link` carries stated delivery there.
    Open {
        channel: Channel,
        link: Link,
    },
    /// The peer holds back more than a burst of credit on a channel: the link ends.
    End,
}

struct Lane {
    burst: u64,
    opened: bool,
    credit: u64,
    held: VecDeque<EncodedData>,
    owed: u64,
}

pub(super) struct Ledger<P: PublicKey> {
    peer: P,
    link: Link,
    granting: bool,
    lanes: BTreeMap<Channel, Lane>,
}

impl<P: PublicKey> Ledger<P> {
    /// A ledger for the stated channels, each with its quota burst.
    pub(super) fn new(
        peer: P,
        link: Link,
        bursts: impl IntoIterator<Item = (Channel, u64)>,
    ) -> Self {
        let lanes = bursts
            .into_iter()
            .map(|(channel, burst)| {
                let lane = Lane {
                    burst,
                    opened: false,
                    credit: 0,
                    held: VecDeque::new(),
                    owed: 0,
                };
                (channel, lane)
            })
            .collect();
        Self {
            peer,
            link,
            granting: false,
            lanes,
        }
    }

    pub(super) fn on(&mut self, event: Event, steps: &mut Vec<Step<P>>) {
        match event {
            Event::Stated { token, data } => self.on_stated(token, data, steps),
            Event::PeerCredit { channel, amount } => self.on_peer_credit(channel, amount, steps),
            Event::PeerRefused { channel, token } => self.on_peer_refused(channel, token, steps),
            Event::Returned(channel) => self.on_returned(channel),
            Event::Refuse { channel, token } => self.on_refuse(channel, token, steps),
            Event::Activated => self.on_activated(),
        }
    }

    /// Writes the credit owed on every lane, once the events that were ready are in.
    pub(super) fn settle(&mut self, steps: &mut Vec<Step<P>>) {
        for (channel, lane) in &mut self.lanes {
            if lane.owed == 0 {
                continue;
            }
            steps.push(Step::Write(Frame::Credit {
                channel: *channel,
                amount: lane.owed,
            }));
            lane.owed = 0;
        }
    }

    fn on_stated(&mut self, token: Token, data: EncodedData, steps: &mut Vec<Step<P>>) {
        let channel = data.channel;
        let lane = self
            .lanes
            .get_mut(&channel)
            .expect("stated message on a channel without a lane");
        if !lane.opened {
            steps.push(Step::Tell {
                channel,
                fate: Fate::Refused {
                    peer: self.peer.clone(),
                    token,
                    why: Refusal::NotStated,
                },
            });
            return;
        }
        if lane.held.len() as u64 >= lane.burst {
            steps.push(Step::Tell {
                channel,
                fate: Fate::Refused {
                    peer: self.peer.clone(),
                    token,
                    why: Refusal::NoLink,
                },
            });
            steps.push(Step::End);
            return;
        }
        steps.push(Step::Tell {
            channel,
            fate: Fate::Queued {
                peer: self.peer.clone(),
                token,
                link: self.link,
            },
        });
        lane.held.push_back(data);
        Self::release(lane, steps);
    }

    fn on_peer_credit(&mut self, channel: Channel, amount: u64, steps: &mut Vec<Step<P>>) {
        let Some(lane) = self.lanes.get_mut(&channel) else {
            return;
        };
        if !lane.opened {
            lane.opened = true;
            steps.push(Step::Open {
                channel,
                link: self.link,
            });
        }
        steps.push(Step::Tell {
            channel,
            fate: Fate::Credited {
                peer: self.peer.clone(),
                link: self.link,
                amount,
            },
        });
        lane.credit = lane.credit.saturating_add(amount);
        Self::release(lane, steps);
    }

    fn on_peer_refused(&self, channel: Channel, token: Token, steps: &mut Vec<Step<P>>) {
        if !self.lanes.contains_key(&channel) {
            return;
        }
        steps.push(Step::Tell {
            channel,
            fate: Fate::Refused {
                peer: self.peer.clone(),
                token,
                why: Refusal::NoSubchannel,
            },
        });
    }

    fn on_returned(&mut self, channel: Channel) {
        if let Some(lane) = self.lanes.get_mut(&channel) {
            lane.owed += 1;
        }
    }

    fn on_refuse(&self, channel: Channel, token: Token, steps: &mut Vec<Step<P>>) {
        steps.push(Step::Write(Frame::Refused { channel, token }));
    }

    fn on_activated(&mut self) {
        if self.granting {
            return;
        }
        self.granting = true;
        for lane in self.lanes.values_mut() {
            lane.owed += lane.burst;
        }
    }

    fn release(lane: &mut Lane, steps: &mut Vec<Step<P>>) {
        while lane.credit > 0 {
            let Some(data) = lane.held.pop_front() else {
                return;
            };
            lane.credit -= 1;
            steps.push(Step::Write(Frame::Data(data)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use commonware_cryptography::{Signer as _, ed25519};
    use commonware_runtime::{IoBuf, IoBufs};

    type Peer = ed25519::PublicKey;

    fn peer() -> Peer {
        ed25519::PrivateKey::from_seed(1).public_key()
    }

    fn data(channel: Channel, token: Token) -> EncodedData {
        EncodedData::stated(channel, token, IoBufs::from(IoBuf::from(b"ask")))
    }

    fn fates(steps: &[Step<Peer>]) -> Vec<Fate<Peer>> {
        steps
            .iter()
            .filter_map(|step| match step {
                Step::Tell { fate, .. } => Some(fate.clone()),
                Step::Write(_) | Step::Open { .. } | Step::End => None,
            })
            .collect()
    }

    fn data_writes(steps: &[Step<Peer>]) -> usize {
        steps
            .iter()
            .filter(|step| matches!(step, Step::Write(Frame::Data(_))))
            .count()
    }

    #[test]
    fn a_link_the_peer_never_credited_refuses_as_not_stated() {
        let mut ledger = Ledger::new(peer(), 4, [(9, 2)]);
        let mut steps = Vec::new();
        ledger.on(
            Event::Stated {
                token: 1,
                data: data(9, 1),
            },
            &mut steps,
        );
        assert_eq!(
            fates(&steps),
            vec![Fate::Refused {
                peer: peer(),
                token: 1,
                why: Refusal::NotStated
            }]
        );
        assert_eq!(data_writes(&steps), 0);
    }

    #[test]
    fn credit_opens_the_link_and_writes_only_within_it() {
        let mut ledger = Ledger::new(peer(), 4, [(9, 2)]);
        let mut steps = Vec::new();
        ledger.on(
            Event::PeerCredit {
                channel: 9,
                amount: 1,
            },
            &mut steps,
        );
        assert!(matches!(
            steps.as_slice(),
            [
                Step::Open {
                    channel: 9,
                    link: 4
                },
                Step::Tell {
                    channel: 9,
                    fate: Fate::Credited {
                        link: 4,
                        amount: 1,
                        ..
                    }
                }
            ]
        ));

        steps.clear();
        for token in [1, 2] {
            ledger.on(
                Event::Stated {
                    token,
                    data: data(9, token),
                },
                &mut steps,
            );
        }
        assert_eq!(
            fates(&steps),
            vec![
                Fate::Queued {
                    peer: peer(),
                    token: 1,
                    link: 4
                },
                Fate::Queued {
                    peer: peer(),
                    token: 2,
                    link: 4
                },
            ]
        );
        assert_eq!(data_writes(&steps), 1);

        steps.clear();
        ledger.on(
            Event::PeerCredit {
                channel: 9,
                amount: 3,
            },
            &mut steps,
        );
        assert!(matches!(
            fates(&steps).as_slice(),
            [Fate::Credited {
                link: 4,
                amount: 3,
                ..
            }]
        ));
        assert_eq!(data_writes(&steps), 1);
    }

    #[test]
    fn a_peer_that_holds_back_more_than_a_burst_ends_the_link() {
        let mut ledger = Ledger::new(peer(), 4, [(9, 2)]);
        let mut steps = Vec::new();
        ledger.on(
            Event::PeerCredit {
                channel: 9,
                amount: 1,
            },
            &mut steps,
        );
        for token in [1, 2, 3] {
            ledger.on(
                Event::Stated {
                    token,
                    data: data(9, token),
                },
                &mut steps,
            );
        }
        assert!(!steps.iter().any(|step| matches!(step, Step::End)));

        steps.clear();
        ledger.on(
            Event::Stated {
                token: 4,
                data: data(9, 4),
            },
            &mut steps,
        );
        assert_eq!(
            fates(&steps),
            vec![Fate::Refused {
                peer: peer(),
                token: 4,
                why: Refusal::NoLink
            }]
        );
        assert!(matches!(steps.last(), Some(Step::End)));
        assert_eq!(data_writes(&steps), 0);
    }

    #[test]
    fn a_peer_refusal_is_told_as_no_subchannel() {
        let mut ledger = Ledger::new(peer(), 4, [(9, 2)]);
        let mut steps = Vec::new();
        ledger.on(
            Event::PeerRefused {
                channel: 9,
                token: 5,
            },
            &mut steps,
        );
        ledger.on(
            Event::PeerRefused {
                channel: 8,
                token: 6,
            },
            &mut steps,
        );
        assert_eq!(
            fates(&steps),
            vec![Fate::Refused {
                peer: peer(),
                token: 5,
                why: Refusal::NoSubchannel
            }]
        );
    }

    #[test]
    fn activation_grants_each_burst_once_and_returns_coalesce() {
        let mut ledger = Ledger::<Peer>::new(peer(), 4, [(9, 2), (11, 3)]);
        let mut steps = Vec::new();
        ledger.on(Event::Activated, &mut steps);
        ledger.on(Event::Activated, &mut steps);
        ledger.settle(&mut steps);
        let credits: Vec<(Channel, u64)> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Write(Frame::Credit { channel, amount }) => Some((*channel, *amount)),
                _ => None,
            })
            .collect();
        assert_eq!(credits, vec![(9, 2), (11, 3)]);

        steps.clear();
        ledger.on(Event::Returned(9), &mut steps);
        ledger.on(Event::Returned(9), &mut steps);
        ledger.on(
            Event::Refuse {
                channel: 11,
                token: 7,
            },
            &mut steps,
        );
        ledger.settle(&mut steps);
        assert!(matches!(
            steps.as_slice(),
            [
                Step::Write(Frame::Refused {
                    channel: 11,
                    token: 7
                }),
                Step::Write(Frame::Credit {
                    channel: 9,
                    amount: 2
                }),
            ]
        ));
        steps.clear();
        ledger.settle(&mut steps);
        assert!(steps.is_empty());
    }
}
