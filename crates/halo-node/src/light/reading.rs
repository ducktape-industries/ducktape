//! How a light node reads: as its node tells it unless it verifies; when it does, each row proven
//! at the first close at or after a height (a pinned read: at exactly its pin's close), paging back
//! through the log, and a renamed program's rows from the log its place row binds it to.
use super::*;

impl LightNode {
    pub async fn follow(&self, way_moves: tokio::sync::watch::Receiver<u64>) -> Result<(), String> {
        self.following(|height| self.past(height), way_moves).await
    }

    pub(super) async fn following<F>(
        &self,
        past: impl Fn(u64) -> F,
        mut way_moves: tokio::sync::watch::Receiver<u64>,
    ) -> Result<(), String>
    where
        F: std::future::Future<Output = Result<u64, String>>,
    {
        let mut heard = 0;
        let mut unheard: u64 = 0;
        loop {
            let trust = self.trusted()?;
            let length = trust.epoch_length;
            let next = opening(trust.epoch, length).max(opening(heard / length, length));
            let _ = way_moves.borrow_and_update();
            heard = match past(next).await {
                Ok(heard) => heard,
                Err(why) => {
                    unheard += 1;
                    if unheard.is_power_of_two() {
                        tracing::warn!(
                            target: TARGET,
                            event = "light_heads_unheard",
                            attempts = unheard,
                            %why,
                            "no source told the light node its heads; it asks again once the halo's way to the network moves"
                        );
                    }
                    if way_moves.changed().await.is_err() {
                        return Err("the halo's mesh stopped".to_owned());
                    }
                    continue;
                }
            };
            unheard = 0;
            let asked = Prove {
                program: light::NETWORK.into(),
                rows: Vec::new(),
            };
            if let Err(why) = self.proved(&asked, Patience::Fails).await {
                tracing::warn!(
                    target: TARGET,
                    event = "light_close_unfollowed",
                    epoch = trust.epoch,
                    %why,
                    "no source proved the newest epoch close; the light node tries at the next"
                );
            }
        }
    }

    pub async fn seek(
        &self,
        program: &str,
        rows: &[Seek],
        after: u64,
        patience: Patience,
    ) -> Result<Vec<Sought>, String> {
        match self.verify {
            true => self.verified(program, rows, after, patience).await,
            false => self.unverified(program, rows, patience).await,
        }
    }

    pub async fn seek_through<S, F, P, G>(
        &self,
        program: &str,
        rows: &[Seek],
        at: u64,
        scan: S,
        prove: P,
    ) -> Result<Vec<Sought>, String>
    where
        S: Fn(Scan) -> F,
        F: std::future::Future<Output = Result<Vec<Entry>, String>>,
        P: Fn(Prove) -> G,
        G: std::future::Future<Output = Result<Proved, String>>,
    {
        match self.verify {
            true => self.pinned(program, rows, at, prove).await,
            false => told(rows, scan).await,
        }
    }

    pub async fn pinned<P, G>(
        &self,
        program: &str,
        rows: &[Seek],
        at: u64,
        prove: P,
    ) -> Result<Vec<Sought>, String>
    where
        P: Fn(Prove) -> G,
        G: std::future::Future<Output = Result<Proved, String>>,
    {
        let checked = |asked: Prove| {
            let told = prove(asked.clone());
            async move { self.trusted_proof(&asked, told.await?) }
        };
        self.pinned_seeking(program, rows, at, checked).await
    }

    pub(super) async fn pinned_seeking<P, F>(
        &self,
        program: &str,
        rows: &[Seek],
        at: u64,
        proved: P,
    ) -> Result<Vec<Sought>, String>
    where
        P: Fn(Prove) -> F,
        F: std::future::Future<Output = Result<Proof, String>>,
    {
        let at_the_pin = |asked: Prove| {
            let told = proved(asked);
            async move { at_pin(told.await?, at) }
        };
        let past = |height| self.past(height);
        self.bound_seeking(program, rows, at, at_the_pin, past)
            .await
    }

    async fn verified(
        &self,
        program: &str,
        rows: &[Seek],
        after: u64,
        patience: Patience,
    ) -> Result<Vec<Sought>, String> {
        let proved = |asked: Prove| async move { self.proved(&asked, patience).await };
        let past = |height| self.past(height);
        self.bound_seeking(program, rows, after, proved, past).await
    }

    async fn unverified(
        &self,
        program: &str,
        rows: &[Seek],
        patience: Patience,
    ) -> Result<Vec<Sought>, String> {
        let Some(node) = self.sources.first() else {
            return Err("the light node has no node to read through".to_owned());
        };
        let node = &patience.through(node);
        let scan = |scan: Scan| async move {
            (node.scan(Layer::Confirmed, program, &scan).await).map_err(|error| error.to_string())
        };
        told(rows, scan).await
    }

    pub(super) async fn bound_seeking<P, F, Q, G>(
        &self,
        program: &str,
        rows: &[Seek],
        after: u64,
        proved: P,
        past: Q,
    ) -> Result<Vec<Sought>, String>
    where
        P: Fn(Prove) -> F,
        F: std::future::Future<Output = Result<Proof, String>>,
        Q: Fn(u64) -> G,
        G: std::future::Future<Output = Result<u64, String>>,
    {
        let read = self.seeking(program, rows, after, &proved, &past).await?;
        if read.log == program {
            return Ok(read.sought);
        }
        let place = [Seek {
            key: host::place(program),
            value: None,
        }];
        let placed = self
            .seeking(light::NETWORK, &place, read.close, &proved, &past)
            .await?;
        match binds(&placed.sought, &read.log) {
            true => Ok(read.sought),
            false => Err(format!(
                "a source proved {program}'s rows in the log of {}, where no close at or after \
                 {} places it",
                read.log, read.close
            )),
        }
    }

    pub(super) async fn seeking<P, F, Q, G>(
        &self,
        program: &str,
        rows: &[Seek],
        after: u64,
        proved: P,
        past: Q,
    ) -> Result<Read, String>
    where
        P: Fn(Prove) -> F,
        F: std::future::Future<Output = Result<Proof, String>>,
        Q: Fn(u64) -> G,
        G: std::future::Future<Output = Result<u64, String>>,
    {
        let mut sought: Vec<Option<Sought>> = rows.iter().map(|_| None).collect();
        let mut before: Vec<Option<u64>> = vec![None; rows.len()];
        let mut started: Vec<Option<u64>> = vec![None; rows.len()];
        let mut paged = None;
        let mut passed: Option<u64> = None;
        let mut read_as: Option<String> = None;
        let mut close = 0;
        loop {
            let open: Vec<usize> = (0..rows.len())
                .filter(|at| sought[*at].is_none())
                .take(MOST_LISTED as usize)
                .collect();
            if open.is_empty() {
                return Ok(Read {
                    sought: sought.into_iter().flatten().collect(),
                    log: read_as.unwrap_or_else(|| program.to_owned()),
                    close,
                });
            }
            let asked = Prove {
                program: program.into(),
                rows: open
                    .iter()
                    .map(|at| Asked {
                        key: rows[*at].key.clone(),
                        value: rows[*at].value.clone(),
                        before: before[*at],
                    })
                    .collect(),
            };
            let (accepted, proved) = match proved(asked).await? {
                Proof::At(at) => *at,
                Proof::Early(early) => {
                    let heads_passed_its_end = passed.is_some_and(|head| head > early.ends);
                    if heads_passed_its_end {
                        return Err(format!("{early}, which a source's heads have passed"));
                    }
                    before.fill(None);
                    paged = None;
                    passed = Some(past(early.waits).await?);
                    continue;
                }
            };
            if !paged_on(paged, accepted.height, after) {
                before.fill(None);
                paged = None;
                continue;
            }
            let log = placed_at(
                program,
                accepted.roots.iter().map(|root| root.program.as_str()),
            );
            let first = read_as.get_or_insert_with(|| log.to_owned());
            if first.as_str() != log {
                return Err(format!(
                    "sources proved {program}'s rows in the logs of both {first} and {log}"
                ));
            }
            close = close.max(accepted.height);
            let mut waits = false;
            for at in open {
                let key = &rows[at].key;
                let whole = rows[at].value.is_none();
                if before[at].is_none() {
                    started[at] = logged(&accepted, log);
                }
                let size = started[at];
                let found = proved.rows.iter().find(|row| &row.key == key);
                let stepped = match step(found.map(|row| &row.found), accepted.height >= after) {
                    Step::Page(end) if whole => match self.recall(program, key, end, size) {
                        Some(value) => Step::Found(value),
                        None => Step::Page(end),
                    },
                    stepped => stepped,
                };
                match stepped {
                    Step::Found(value) => {
                        if whole {
                            self.remember(program, key, size, &value, before[at].is_some());
                        }
                        sought[at] = Some(Sought::Written(value));
                    }
                    Step::Missing => {
                        self.forget(program, key);
                        sought[at] = Some(Sought::Missing);
                    }
                    Step::Page(end) if goes_back(before[at], end) => {
                        before[at] = Some(end);
                        paged = Some(accepted.height);
                    }
                    Step::Page(end) => {
                        return Err(format!(
                            "a source sent the read of {program} row {} back to {end}, no \
                             earlier than it was asked",
                            abi::hex(key)
                        ));
                    }
                    Step::Wait => waits = true,
                }
            }
            if waits {
                before.fill(None);
                paged = None;
                past(accepted.block.max(self.tip())).await?;
            }
        }
    }

    fn remembered(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, Vec<u8>), Remembered>> {
        self.remembered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn remember(&self, program: &str, key: &[u8], size: Option<u64>, value: &[u8], paged: bool) {
        let mut remembered = self.remembered();
        let row = (program.to_owned(), key.to_vec());
        let Some(size) = size.filter(|_| paged || remembered.contains_key(&row)) else {
            return;
        };
        let value = value.to_vec();
        remembered.insert(row, Remembered { size, value });
    }

    fn forget(&self, program: &str, key: &[u8]) {
        self.remembered()
            .remove(&(program.to_owned(), key.to_vec()));
    }

    fn recall(&self, program: &str, key: &[u8], end: u64, size: Option<u64>) -> Option<Vec<u8>> {
        let size = size?;
        let mut remembered = self.remembered();
        let row = (program.to_owned(), key.to_vec());
        let held = remembered.get(&row)?.size;
        if size < held {
            remembered.remove(&row);
            return None;
        }
        if end > held {
            return None;
        }
        let kept = remembered.get_mut(&row)?;
        kept.size = size;
        Some(kept.value.clone())
    }

    pub async fn proof<P, G>(
        &self,
        asked: &Prove,
        proved: Proved,
        prove: P,
    ) -> Result<(u64, light::Proved), String>
    where
        P: Fn(Prove) -> G,
        G: std::future::Future<Output = Result<Proved, String>>,
    {
        let first = self.trusted_proof(asked, proved)?;
        let checked = |asked: Prove| {
            let told = prove(asked.clone());
            async move { self.trusted_proof(&asked, told.await?) }
        };
        self.bound_proof(asked, first, checked).await
    }

    pub(super) async fn bound_proof<P, F>(
        &self,
        asked: &Prove,
        proof: Proof,
        proved: P,
    ) -> Result<(u64, light::Proved), String>
    where
        P: Fn(Prove) -> F,
        F: std::future::Future<Output = Result<Proof, String>>,
    {
        let (accepted, proven) = match proof {
            Proof::At(at) => *at,
            Proof::Early(early) => return Err(early.to_string()),
        };
        let opened = accepted.roots.iter().map(|root| root.program.as_str());
        let log = placed_at(&asked.program, opened);
        if log == asked.program {
            return Ok((accepted.height, proven));
        }
        let place = [Seek {
            key: host::place(&asked.program),
            value: None,
        }];
        let placed = self
            .pinned_seeking(light::NETWORK, &place, accepted.height, proved)
            .await?;
        match binds(&placed, log) {
            true => Ok((accepted.height, proven)),
            false => Err(format!(
                "a source proved {}'s rows in the log of {log}, where the close at {} does not \
                 place it",
                asked.program, accepted.height
            )),
        }
    }

    async fn proved(&self, asked: &Prove, patience: Patience) -> Result<Proof, String> {
        let trust = self.trusted()?;
        let mut refused = Vec::new();
        let mut proven = None;
        for source in &self.sources {
            let source = patience.through(source);
            let proved = match source.prove(asked).await {
                Ok(proved) => proved,
                Err(error) => {
                    refused.push(format!("{}: {error}", source.base()));
                    continue;
                }
            };
            match self.accepted(&trust, asked, &proved)? {
                Ok(accepted) => return Ok(Proof::At(Box::new((accepted, proved)))),
                Err(Refused::Earlier { header, .. }) => proven = proven.max(Some(header)),
                Err(refusal) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "light_proof_refused",
                        source = source.base(),
                        %refusal,
                        "a source's proof is refused; the light node asks the next"
                    );
                    refused.push(format!("{}: {refusal}", source.base()));
                }
            }
        }
        let Some(proven) = proven else {
            return Err(refused.join("; "));
        };
        let early = behind(&trust, proven, self.tip());
        let attempts = self.behind.fetch_add(1, Ordering::Relaxed) + 1;
        if attempts.is_power_of_two() {
            tracing::warn!(
                target: TARGET,
                event = "light_proof_early",
                attempts,
                trusted = early.trusted,
                proven = early.proven,
                waits = early.waits,
                ends = early.ends,
                "no source proves a close from the trusted epoch on; a read asks again at its \
                 sources' next head and fails if they pass the trusted epoch's end still behind it"
            );
        }
        Ok(Proof::Early(early))
    }

    fn trusted_proof(&self, asked: &Prove, proved: Proved) -> Result<Proof, String> {
        let trust = self.trusted()?;
        match self.accepted(&trust, asked, &proved)? {
            Ok(accepted) => Ok(Proof::At(Box::new((accepted, proved)))),
            Err(Refused::Earlier { header, .. }) => {
                Ok(Proof::Early(behind(&trust, header, self.tip())))
            }
            Err(refusal) => Err(refusal.to_string()),
        }
    }

    fn accepted(
        &self,
        trust: &Trust,
        asked: &Prove,
        proved: &Proved,
    ) -> Result<Result<Accepted, Refused>, String> {
        let opened = proved
            .header
            .roots
            .iter()
            .map(|(_, root)| root.program.as_str());
        let log = placed_at(&asked.program, opened).to_owned();
        let (moved, accepted) = match trust.read(&log, proved) {
            Ok(read) => read,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.behind.store(0, Ordering::Relaxed);
        self.moved(moved)?;
        if stamped(&accepted, trust.epoch_length) {
            self.stamps.store(true, Ordering::Relaxed);
        }
        Ok(Ok(accepted))
    }

    async fn past(&self, height: u64) -> Result<u64, String> {
        let mut unheard = Vec::new();
        for source in self.sources.iter().cycle() {
            match heard_past(source, height, &self.tip).await {
                Ok(Some(head)) => return Ok(head),
                Ok(None) => unheard.clear(),
                Err(error) => unheard.push(format!("{}: {error}", source.base())),
            }
            if unheard.len() == self.sources.len() {
                let first = self.sources[0].clone().patient();
                return match heard_past(&first, height, &self.tip).await {
                    Ok(Some(head)) => Ok(head),
                    Ok(None) | Err(_) => {
                        Err(format!("no source told its heads: {}", unheard.join("; ")))
                    }
                };
            }
        }
        Err("the light node has no source".to_owned())
    }

    pub(super) fn moved(&self, moved: Trust) -> Result<(), String> {
        let mut trust = self
            .trust
            .lock()
            .map_err(|_| "the light node's trust is poisoned".to_owned())?;
        if moved.epoch <= trust.epoch {
            return Ok(());
        }
        let next = self.kept.with_extension("next");
        std::fs::write(&next, abi::encode(&moved))
            .and_then(|()| std::fs::rename(&next, &self.kept))
            .map_err(|error| {
                format!(
                    "the trust of epoch {} is not kept in {}: {error}",
                    moved.epoch,
                    self.kept.display()
                )
            })?;
        *trust = moved;
        Ok(())
    }
}

async fn heard_past(source: &Client, height: u64, tip: &AtomicU64) -> crate::Result<Option<u64>> {
    let mut heads = source.heads().await?;
    let mut heard = false;
    while let Some(head) = heads.next().await {
        match head {
            Ok(head) => {
                tip.fetch_max(head.height, Ordering::Relaxed);
                if head.height > height {
                    return Ok(Some(head.height));
                }
                heard = true;
            }
            Err(error) if !heard => return Err(error.into()),
            Err(_) => return Ok(None),
        }
    }
    match heard {
        true => Ok(None),
        false => Err(crate::Error::Client(node_client::Error::Closed)),
    }
}

fn at_pin(proof: Proof, at: u64) -> Result<Proof, String> {
    let (accepted, proved) = match proof {
        Proof::At(proven) => *proven,
        Proof::Early(early) => {
            return Err(format!(
                "the pinned close at {at} is behind the light node's trust: {early}"
            ));
        }
    };
    if accepted.height != at {
        return Err(format!(
            "the node proved its pin's rows at the close at {}, not at its pin {at}",
            accepted.height
        ));
    }
    let unheld = proved.rows.iter().find(|row| row.found == Found::Unheld);
    if let Some(row) = unheld {
        return Err(format!(
            "the node's log no longer holds row {} at its pin {at}",
            abi::hex(&row.key)
        ));
    }
    Ok(Proof::At(Box::new((accepted, proved))))
}
