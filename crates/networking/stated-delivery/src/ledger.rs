//! What one link owes and is owed for its stated messages: what the peer lets this side send, what waits
//! for its credit, and the credit this side has still to write. It does nothing itself: each event
//! answers the steps its lane takes, in order.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};

use crate::{Channel, Fate, Frame, Handed, Link, Refusal, Token};

pub(crate) enum Event {
    PeerCredit { channel: Channel, amount: u64 },
    PeerRefused { channel: Channel, token: Token },
    Done(Channel),
    Untaken { channel: Channel, token: Token },
    Activated,
}

#[derive(Debug, PartialEq)]
pub enum Written<M> {
    Message(M),
    Frame(Frame),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step<P, M> {
    Write(Written<M>),
    Tell { channel: Channel, fate: Fate<P> },
    Open(Channel),
    End,
}

struct Line<M> {
    burst: u64,
    opened: bool,
    credit: u64,
    held: VecDeque<M>,
    owed: u64,
}

pub(crate) struct Ledger<P, M> {
    peer: P,
    link: Link,
    granting: bool,
    lines: BTreeMap<Channel, Line<M>>,
}

impl<P: Clone, M> Ledger<P, M> {
    pub(crate) fn new(
        peer: P,
        link: Link,
        bursts: impl IntoIterator<Item = (Channel, u64)>,
    ) -> Self {
        let lines = bursts.into_iter().map(|(channel, burst)| {
            let line = Line {
                burst,
                opened: false,
                credit: 0,
                held: VecDeque::new(),
                owed: 0,
            };
            (channel, line)
        });
        Ledger {
            peer,
            link,
            granting: false,
            lines: lines.collect(),
        }
    }

    pub(crate) fn send(&mut self, handed: Handed<M>, steps: &mut Vec<Step<P, M>>) {
        let Handed {
            channel,
            token,
            message,
            ..
        } = handed;
        let line = self
            .lines
            .get_mut(&channel)
            .expect("a stated message is handed only on a stated channel");
        let refused = |why| Step::Tell {
            channel,
            fate: Fate::Refused {
                peer: self.peer.clone(),
                token,
                why,
            },
        };
        if !line.opened {
            steps.push(refused(Refusal::NotStated));
            return;
        }
        let holds_back = line.held.len() as u64 >= line.burst;
        if holds_back {
            steps.push(refused(Refusal::NoLink));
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
        line.held.push_back(message);
        line.release(steps);
    }

    pub(crate) fn on(&mut self, event: Event, steps: &mut Vec<Step<P, M>>) {
        match event {
            Event::PeerCredit { channel, amount } => self.credited(channel, amount, steps),
            Event::PeerRefused { channel, token } => self.refused(channel, token, steps),
            Event::Done(channel) => {
                if let Some(line) = self.lines.get_mut(&channel) {
                    line.owed += 1;
                }
            }
            Event::Untaken { channel, token } => {
                let refused = Frame::Refused { channel, token };
                steps.push(Step::Write(Written::Frame(refused)));
            }
            Event::Activated => self.activated(),
        }
    }

    pub(crate) fn settle(&mut self, steps: &mut Vec<Step<P, M>>) {
        for (channel, line) in &mut self.lines {
            let amount = std::mem::take(&mut line.owed);
            if amount > 0 {
                let credit = Frame::Credit {
                    channel: *channel,
                    amount,
                };
                steps.push(Step::Write(Written::Frame(credit)));
            }
        }
    }

    fn credited(&mut self, channel: Channel, amount: u64, steps: &mut Vec<Step<P, M>>) {
        let Some(line) = self.lines.get_mut(&channel) else {
            return;
        };
        if !line.opened {
            line.opened = true;
            steps.push(Step::Open(channel));
        }
        steps.push(Step::Tell {
            channel,
            fate: Fate::Credited {
                peer: self.peer.clone(),
                link: self.link,
                amount,
            },
        });
        line.credit = line.credit.saturating_add(amount);
        line.release(steps);
    }

    fn refused(&self, channel: Channel, token: Token, steps: &mut Vec<Step<P, M>>) {
        if !self.lines.contains_key(&channel) {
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

    fn activated(&mut self) {
        if self.granting {
            return;
        }
        self.granting = true;
        for line in self.lines.values_mut() {
            line.owed += line.burst;
        }
    }
}

impl<M> Line<M> {
    fn release<P>(&mut self, steps: &mut Vec<Step<P, M>>) {
        while self.credit > 0 {
            let Some(message) = self.held.pop_front() else {
                return;
            };
            self.credit -= 1;
            steps.push(Step::Write(Written::Message(message)));
        }
    }
}
