// The side of a device already on the account: it finds the request a typed code leads to, seals its
// consent for the device that shows the code, and sees that device's key come onto the account.

use abi::kernel::identity::{Admission, CONSENT_NAMESPACE, Consent};
use abi::reason;

use crate::network::{Asking, Fault, Holder, Network, Standing, Unjoined};
use crate::{Code, NewKey, fingerprint};

const NO_END: u64 = u64::MAX;

/// The request a typed code leads to: the key it would put on the account.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub code: Code,
    pub asking: Asking,
}

impl Request {
    pub async fn find<N: Network>(
        network: &N,
        typed: &str,
    ) -> Result<Request, Unjoined<N::Failed>> {
        let code = Code::typed(typed).ok_or(Unjoined::NotACode)?;
        match network.asking(code.place()).await? {
            Standing::Asks(asking) => Ok(Request { code, asking }),
            Standing::Nothing => Err(Unjoined::NoneWaiting(network.name().to_owned())),
            Standing::Unread => Err(Unjoined::Unread),
        }
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.asking.key)
    }

    /// Consents, as the key that speaks to `network`, to this request's key joining `account`. A request
    /// that stands no more is none of its failures: an earlier approval may have let the device in, which
    /// `let_in` tells.
    pub async fn approve<N: Network>(
        &self,
        network: &N,
        account: u64,
    ) -> Result<(), Unjoined<N::Failed>> {
        let asking = NewKey {
            network: network.name().as_bytes().to_vec(),
            scheme: self.asking.scheme,
            key: self.asking.key.clone(),
        };
        let admission = Admission {
            network: asking.network.clone(),
            scheme: asking.scheme,
            key: asking.key.clone(),
            generation: network.generation(&asking.key).await?,
            account,
            expires_at: NO_END,
        };
        let proof = network
            .sign(CONSENT_NAMESPACE, &admission.preimage())
            .await
            .map_err(Fault::Failed)?;
        let consent = Consent {
            key: network.key(),
            account,
            expires_at: NO_END,
            proof,
        };
        let request = self.asking.request;
        let answer = crate::answer(&self.code, &asking, request, &self.asking.hello, &consent)
            .ok_or(Unjoined::Unread)?;
        match network.answer_asking(request, answer).await {
            Err(Fault::Refused(refusal)) if refusal.reason == reason::NOT_FOUND => Ok(()),
            Err(Fault::Refused(refusal)) if refusal.reason == reason::WRONG_STATE => {
                Err(Unjoined::Spent)
            }
            answered => Ok(answered?),
        }
    }

    /// Waits until this request's key is on `account`.
    pub async fn let_in<N: Network>(
        &self,
        network: &N,
        account: u64,
    ) -> Result<(), Unjoined<N::Failed>> {
        network
            .watch(async || {
                let standing = network.asking(self.code.place()).await?;
                let stands = standing.of(self.asking.request).is_some();
                let on = network.holder(&self.asking.key).await?;
                Ok(joined(on, stands, account))
            })
            .await?
    }
}

fn joined<F>(on: Option<Holder>, stands: bool, account: u64) -> Option<Result<(), Unjoined<F>>> {
    match (on, stands) {
        (Some(holder), _) if holder.account == account => Some(Ok(())),
        (Some(holder), _) => Some(Err(Unjoined::Elsewhere(holder.account))),
        (None, true) => None,
        (None, false) => Some(Err(Unjoined::Stopped)),
    }
}
