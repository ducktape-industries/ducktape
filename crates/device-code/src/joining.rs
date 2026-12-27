// The new device's side: its request lands, it shows the code that leads another device there, and it
// puts its key on the account whose consent that code opens.

use abi::kernel::identity::Consent;

use crate::network::{Asked, Fault, Holder, Network, Unjoined};
use crate::{Asker, Code, NewKey};

/// A request of this device that landed. From here on it stands on the network, so whoever asked takes
/// it back (`Network::stop_asking`) unless it ends in a join.
pub struct Landed {
    asker: Asker,
    asked: Asked,
}

impl Landed {
    pub async fn ask<N: Network>(network: &N) -> Result<Landed, Unjoined<N::Failed>> {
        let asker = Asker::new(NewKey {
            network: network.name().as_bytes().to_vec(),
            scheme: network.scheme(),
            key: network.key(),
        });
        let asked = network.ask_to_join(asker.hello()).await?;
        Ok(Landed { asker, asked })
    }

    pub fn request(&self) -> u64 {
        self.asked.request
    }

    /// The request with its code, once it stands where that code leads: any other is never shown.
    pub async fn found<N: Network>(self, network: &N) -> Result<Joining, Unjoined<N::Failed>> {
        let joining = Joining::of(self.asker, self.asked).ok_or(Unjoined::Misplaced)?;
        let place = joining.code.place();
        let standing = network
            .watch(async || network.asking(place).await.map(Some))
            .await?;
        match standing.of(joining.request) {
            Some(_) => Ok(joining),
            None => Err(Unjoined::Misplaced),
        }
    }
}

/// A new device while its code is shown, and how many of the answers it read.
pub struct Joining {
    asker: Asker,
    code: Code,
    request: u64,
    read: u32,
}

/// What became of a new device's request since its code was last shown.
#[derive(Debug, PartialEq, Eq)]
pub enum Next<F> {
    /// The code still stands, and this is why the last answer did not let the device on.
    Again(Unjoined<F>),
    Joined(Holder),
}

enum Heard {
    Consent(Consent),
    Unopened,
    Joined(Holder),
    Full,
    Gone,
}

impl Joining {
    pub fn of(asker: Asker, asked: Asked) -> Option<Joining> {
        let code = asker.code(asked.place)?;
        Some(Joining {
            asker,
            code,
            request: asked.request,
            read: 0,
        })
    }

    pub fn code(&self) -> &Code {
        &self.code
    }

    pub fn request(&self) -> u64 {
        self.request
    }

    /// Waits for the next answer and puts this device's key on the account it lets it on with `add`,
    /// identity's `AddKey` as this device signs it.
    pub async fn next<N: Network>(
        &mut self,
        network: &N,
        add: impl AsyncFn(Consent) -> Result<(), Fault<N::Failed>>,
    ) -> Result<Next<N::Failed>, Unjoined<N::Failed>> {
        loop {
            match network.watch(async || self.look(network).await).await? {
                Heard::Consent(consent) => {
                    let account = consent.account;
                    if let Err(why) = add(consent).await {
                        return Ok(Next::Again(Unjoined::NotTaken(account, why)));
                    }
                }
                Heard::Unopened => return Ok(Next::Again(Unjoined::Unopened)),
                Heard::Joined(holder) => return Ok(Next::Joined(holder)),
                Heard::Full => return Err(Unjoined::Full),
                Heard::Gone => return Err(Unjoined::Gone),
            }
        }
    }

    async fn look<N: Network>(&mut self, network: &N) -> Result<Option<Heard>, Fault<N::Failed>> {
        let standing = network.asking(self.code.place()).await?;
        let Some(asking) = standing.of(self.request) else {
            let holder = network.holder(&network.key()).await?;
            return Ok(Some(holder.map_or(Heard::Gone, Heard::Joined)));
        };
        let unread = self.read < asking.answered;
        while self.read < asking.answered {
            let consent = self.opened(network, self.read).await?;
            self.read += 1;
            if let Some(consent) = consent {
                return Ok(Some(Heard::Consent(consent)));
            }
        }
        Ok(match (asking.answered < asking.takes, unread) {
            (false, _) => Some(Heard::Full),
            (true, true) => Some(Heard::Unopened),
            (true, false) => None,
        })
    }

    async fn opened<N: Network>(
        &self,
        network: &N,
        nth: u32,
    ) -> Result<Option<Consent>, Fault<N::Failed>> {
        match network.answer(self.request, nth).await {
            Ok(answer) => Ok(answer
                .and_then(|answer| self.asker.open(self.request, &answer.hello, &answer.sealed))),
            Err(Fault::Refused(_)) => Ok(None),
            Err(failed) => Err(failed),
        }
    }
}
