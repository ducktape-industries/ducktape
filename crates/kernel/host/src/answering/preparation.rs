use std::collections::BTreeSet;

use super::*;
use reads::{Preparation, PreparationState, Product};

pub(super) fn key(id: Ticket) -> Vec<u8> {
    [namespace::PREPARATION_ROWS, &id.to_be_bytes()].concat()
}

fn preparation(view: &View<'_>, id: Ticket) -> Result<Option<PreparationRow>> {
    view.get(PARKED, &key(id))?
        .map(|bytes| abi::decode(&bytes).map_err(corrupt))
        .transpose()
}

pub(super) fn given(
    view: &View<'_>,
    id: Ticket,
) -> Result<Option<(ProgramId, Vec<blob::contract::Op>)>> {
    let Some(open) = preparation(view, id)? else {
        return Ok(None);
    };
    Ok(match open.state {
        PreparationState::Asked => None,
        PreparationState::Putting {
            bundle,
            read,
            produced,
        } => Some((open.requester, releases(bundle, &read, &produced))),
    })
}

fn releases(bundle: u64, read: &Read, produced: &[Entry]) -> Vec<blob::contract::Op> {
    let kinds: BTreeSet<&str> = produced
        .iter()
        .chain([&read.entry])
        .map(|entry| entry.kind.as_str())
        .collect();
    kinds
        .into_iter()
        .map(|kind| release(bundle, kind))
        .collect()
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    pub fn preparations(&self) -> Result<Vec<(Ticket, PreparationRow)>> {
        open(
            &self.committed.view(Vec::new()),
            namespace::PREPARATION_ROWS,
        )
    }

    pub async fn preparation_held(&self, bundle: u64, time: u64) -> Result<bool> {
        let height = self.height()?;
        let mut fuel = self.allowance();
        self.preparation_bundle_held(
            bundle,
            height,
            time,
            &Overlay::default(),
            &Stage::default(),
            &mut fuel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn preparation_bundle_held(
        &self,
        bundle: u64,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        fuel: &mut Option<u64>,
    ) -> Result<bool> {
        let asked = blob::contract::Query::Bundle { n: bundle };
        let answer = unit::query(
            self.world(height, time),
            vec![overlay],
            stage,
            &[],
            Origin::System,
            self.role(role::BLOBS)?.clone(),
            abi::encode(&asked),
            fuel,
        )
        .await?;
        let Ok(bytes) = answer else {
            return Ok(false);
        };
        let reply = abi::decode::<blob::contract::Reply>(&bytes);
        Ok(matches!(reply, Ok(blob::contract::Reply::Bundle(Some(bundle))) if bundle.held()))
    }

    pub(super) fn prepare_call(
        &self,
        requester: &str,
        id: Ticket,
        preparation: Preparation,
        height: u64,
        overlay: &mut Overlay,
    ) -> Result<Run> {
        let valid_chunk = preparation.chunk_bytes > 0;
        let valid_kind = blob::is_kind(&preparation.kind);
        let valid = valid_chunk && valid_kind;
        if !valid {
            let refusal = Refusal::new(
                reason::INVALID_INPUT,
                "preparation needs a nonzero chunk size and a blob kind",
            );
            return Ok(Run::finished(refused(refusal)));
        }
        let responders = self.seated_over(&self.committed.view(vec![&*overlay]), height)?;
        let unserved = responders.is_none_or(|seated| seated.preparers(id, height).is_empty());
        if unserved {
            return Ok(Run::finished(refused(reads::unserved())));
        }
        let row = PreparationRow {
            requester: self.parks_as(requester, height).to_owned(),
            preparation,
            made: height,
            state: PreparationState::Asked,
        };
        overlay.set(PARKED, key(id), abi::encode(&row));
        self.opened(id, height, overlay);
        Ok(Run {
            receipt: kernel(Outcome::Applied { output: Vec::new() }),
            status: Status::Deferred,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepared_answer(
        &self,
        signer: &[u8],
        id: Ticket,
        at: u64,
        outcome: std::result::Result<Product, Refusal>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let (open, responders) = {
            let view = self.committed.view(vec![&*overlay]);
            (preparation(&view, id)?, self.seated_over(&view, height)?)
        };
        let Some(mut open) = open else {
            return Ok(refused(not_open(id)));
        };
        let answered = match &open.state {
            PreparationState::Asked => false,
            PreparationState::Putting { .. }
                if !self.schedule.runs(height, Version::UntilAnswered) =>
            {
                true
            }
            PreparationState::Putting { bundle, .. } => {
                let mut fuel = self.allowance();
                self.preparation_bundle_held(*bundle, height, time, overlay, stage, &mut fuel)
                    .await?
            }
        };
        if answered {
            return Ok(refused(Refusal::new(
                reason::WRONG_STATE,
                "preparation is answered already",
            )));
        }
        let theirs_to_answer =
            responders.is_some_and(|seated| seated.preparers(id, open.made).contains(&signer));
        if !theirs_to_answer {
            return Ok(refused(Refusal::new(
                reason::UNAUTHORIZED,
                "preparation is not this key's to answer",
            )));
        }
        let in_bounds = open.made <= at && at <= height;
        if !in_bounds {
            return Ok(refused(Refusal::new(
                reason::INVALID_INPUT,
                "preparation answer is outside its asked and current heights",
            )));
        }
        let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
        self.end_given(id, height, time, &mut receipt, overlay, stage)
            .await?;
        let mut frame = self.open_frame(None, overlay)?;
        let awaited = self
            .awaited(id, height, time, overlay, stage, &mut frame)
            .await?;
        let product = match (awaited, outcome) {
            (false, _) => None,
            (true, Err(refusal)) => {
                self.resume_read(
                    id,
                    Err(refusal),
                    height,
                    time,
                    &mut receipt,
                    overlay,
                    stage,
                    &mut frame,
                )
                .await?;
                None
            }
            (true, Ok(product)) => Some(product),
        };
        let Some(product) = product else {
            self.closed(id, open.made, overlay)?;
            self.close_frame(overlay, &frame);
            return Ok(receipt);
        };
        let mut entries = product.produced.clone();
        entries.push(product.reply.clone());
        let put = self
            .put_read_entries(
                &open.requester,
                &entries,
                height,
                time,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        let bundle = bundle_of(&put.outcome);
        receipt.nested.push(put);
        match bundle {
            Ok(bundle) => {
                let read = Read {
                    entry: product.reply,
                    at,
                };
                open.state = PreparationState::Putting {
                    bundle,
                    read,
                    produced: product.produced,
                };
                overlay.set(PARKED, key(id), abi::encode(&open));
            }
            Err(refusal) => {
                self.closed(id, open.made, overlay)?;
                self.resume_read(
                    id,
                    Err(refusal),
                    height,
                    time,
                    &mut receipt,
                    overlay,
                    stage,
                    &mut frame,
                )
                .await?;
            }
        }
        self.close_frame(overlay, &frame);
        Ok(receipt)
    }

    pub(super) async fn ready_preparation(
        &self,
        id: Ticket,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let open = preparation(&self.committed.view(vec![&*overlay]), id)?;
        let Some(open) = open else {
            return Ok(refused(not_open(id)));
        };
        let PreparationState::Putting {
            bundle,
            read,
            produced,
        } = open.state
        else {
            return Ok(refused(Refusal::new(
                reason::WRONG_STATE,
                "preparation is not answered yet",
            )));
        };
        let mut frame = self.open_frame(None, overlay)?;
        let held = self
            .preparation_bundle_held(bundle, height, time, overlay, stage, &mut frame.fuel)
            .await?;
        if !held {
            self.close_frame(overlay, &frame);
            return Ok(refused(Refusal::new(
                reason::WRONG_STATE,
                "the preparation bundle is not held yet",
            )));
        }
        let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
        self.closed(id, open.made, overlay)?;
        let awaited = self
            .awaited(id, height, time, overlay, stage, &mut frame)
            .await?;
        if awaited {
            self.hold(
                &open.requester,
                &read.entry.id,
                &row_key(id),
                height,
                overlay,
            )?;
            self.resume_read(
                id,
                Ok(abi::encode(&read)),
                height,
                time,
                &mut receipt,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        } else {
            self.end_custody(
                &open.requester,
                releases(bundle, &read, &produced),
                height,
                time,
                &mut receipt,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        }
        self.close_frame(overlay, &frame);
        Ok(receipt)
    }
}
