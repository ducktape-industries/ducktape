//! The engine's automaton, which also tells the buffer of proposed blocks what consensus names as each
//! round's proposal. The buffer hands a block on to followers on that word, never on its sender's.
use std::future::Future;

use chain_frame::block::Digest;
use commonware_consensus::simplex::types::Context;
use commonware_consensus::types::Round;
use commonware_consensus::{Automaton, CertifiableAutomaton, Handoff};
use commonware_cryptography::ed25519::PublicKey;
use commonware_utils::channel::oneshot;

use crate::elector::Makers;
use crate::proposals::{Mailbox, Proposed};

#[derive(Clone)]
pub(crate) struct Naming<A> {
    automaton: A,
    makers: Makers,
    proposals: Mailbox,
}

impl<A> Naming<A> {
    pub(crate) fn new(automaton: A, makers: Makers, proposals: Mailbox) -> Naming<A> {
        Naming {
            automaton,
            makers,
            proposals,
        }
    }

    fn names(&self, round: Round, id: Digest) {
        if let Some(leader) = self.makers.of(round) {
            let leader = leader.clone();
            self.proposals.proposed(Proposed { round, leader, id });
        }
    }
}

impl<A> Automaton for Naming<A>
where
    A: Automaton<Context = Context<Digest, PublicKey>, Digest = Digest>,
{
    type Context = A::Context;
    type Digest = Digest;

    fn propose(
        &mut self,
        context: A::Context,
    ) -> impl Future<Output = oneshot::Receiver<Digest>> + Send {
        self.automaton.propose(context)
    }

    fn verify(
        &mut self,
        context: A::Context,
        id: Digest,
    ) -> impl Future<Output = oneshot::Receiver<bool>> + Send {
        self.names(context.round, id);
        self.automaton.verify(context, id)
    }
}

impl<A> CertifiableAutomaton for Naming<A>
where
    A: CertifiableAutomaton<Context = Context<Digest, PublicKey>, Digest = Digest>,
{
    fn prepare(
        &mut self,
        context: A::Context,
    ) -> impl Future<Output = oneshot::Receiver<Handoff<Digest>>> + Send {
        self.automaton.prepare(context)
    }

    /// A round whose certificate comes before its proposal is certified and never verified.
    fn certify(
        &mut self,
        round: Round,
        id: Digest,
    ) -> impl Future<Output = oneshot::Receiver<bool>> + Send {
        self.names(round, id);
        self.automaton.certify(round, id)
    }
}
