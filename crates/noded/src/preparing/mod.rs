//! The node's preparing worker: at each applied block it hears which changes were asked for that
//! bring code, has each code compiled by a process of its own (`process.rs`) in its turn
//! (`turns.rs`), and signs the ones that finished where this node is seated. The vote's changes and
//! the code of a program that fills a role wait for no other, so nobody holds up the chain's own
//! repair. What was compiled of a code goes once no program runs it or ran it just before and no
//! change waits to bring it.
mod process;
#[cfg(test)]
mod tests;
mod turns;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use abi::carrier::{self, programs};
use abi::chain::{ANCHOR_WINDOW, Body};
use abi::{BlobId, Refusal, Scheme};
use commonware_runtime::Handle;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use host::{Listed, Preparing};
use node::{Frame, Preconfirm, Signing as _};
use runtime::prepare::Job;
use runtime::{Recipe, Runtime};

use crate::{Context, Daemon, Result};

use process::{Ended, Past};
use turns::{Turn, Turns};

const TARGET: &str = "ducktape::preparing";

type Preparation = BoxFuture<'static, Ended>;

pub(crate) fn spawn<E: Context>(daemon: Arc<Daemon<E>>, binary: PathBuf) -> Handle<()> {
    let context = daemon.context.child("preparing");
    context.spawn(move |_| async move {
        let images = match daemon.view() {
            Ok(view) => view.source().images().to_path_buf(),
            Err(_) => return,
        };
        let under = images.clone();
        let prepare = move |job| process::prepare(binary.clone(), under.clone(), job).boxed();
        work(daemon, Desk::new(images, prepare)).await;
    })
}

async fn work<E: Context>(daemon: Arc<Daemon<E>>, mut desk: Desk) {
    let mut tips = daemon.tips.subscribe();
    let mut listed = Listed::default();
    let mut unread: u64 = 0;
    loop {
        let passes = tokio::select! {
            changed = tips.changed() => match changed {
                Ok(()) => true,
                Err(_) => return,
            },
            (of, ended) = desk.ended() => desk.settle(of, ended, *tips.borrow()),
        };
        if !passes {
            continue;
        }
        match pass(&daemon, &mut desk, &mut listed).await {
            Ok(()) => unread = 0,
            Err(error) => {
                unread += 1;
                if unread.is_power_of_two() {
                    tracing::warn!(target: TARGET, event = "preparations_unread", attempts = unread, reason = "programs_query_failed", %error, "the node could not read which codes wait to be prepared");
                }
            }
        }
    }
}

async fn pass<E: Context>(daemon: &Daemon<E>, desk: &mut Desk, listed: &mut Listed) -> Result<()> {
    let view = daemon.view()?;
    let source = view.source();
    let time = daemon.now();
    let preparing = source.preparing(time, listed).await?;
    let held = |key: &[u8]| daemon.forked() || key == daemon.identity;
    let chain = Asking {
        source: &source,
        listed,
        time,
    };
    for owed in desk.work(&preparing, &chain, held).await? {
        let code = abi::hex(owed.code.digest());
        match sign(daemon, owed).await? {
            Ok(()) => {
                tracing::info!(target: TARGET, event = "prepared_signed", code, "the node signed that it prepared a code")
            }
            Err(refusal) => {
                tracing::warn!(target: TARGET, event = "prepared_refused", reason = %refusal.reason, sentence = %refusal.sentence, code, "the node's signature that it prepared a code was refused")
            }
        }
    }
    Ok(())
}

async fn sign<E: Context>(
    daemon: &Daemon<E>,
    owed: Owed,
) -> Result<std::result::Result<(), Refusal>> {
    let anchor = daemon.view()?.tip();
    let act = carrier::Act::Programs(programs::Act::Prepared { code: owed.code });
    let payload = abi::encode(&act);
    if daemon.forked() {
        let body = Body {
            scheme: Scheme::Ed25519,
            signer: owed.key,
            network: daemon.descriptor.id().to_vec(),
            anchor,
            salt: None,
            target: carrier::PROGRAM.to_owned(),
            payload,
            client: None,
        };
        let played = daemon.play(body, Preconfirm::Off).await?;
        return Ok(played.map(|_| ()));
    }
    let network = daemon.descriptor.id();
    let signed = Frame::sign(
        &daemon.key,
        &network,
        anchor,
        None,
        carrier::PROGRAM,
        payload,
    );
    let submitted = daemon.submit(signed.encode(), Preconfirm::Off);
    Ok(submitted.await?.map(|_| ()))
}

/// A signature that `code` is prepared, still to be made with a seated key this node holds.
#[derive(Debug, PartialEq, Eq)]
struct Owed {
    code: BlobId,
    key: Vec<u8>,
}

#[derive(Default)]
struct Lane {
    turns: Turns,
    running: Option<Preparation>,
}

impl Lane {
    async fn ended(&mut self) -> Ended {
        match &mut self.running {
            Some(running) => running.await,
            None => std::future::pending().await,
        }
    }
}

/// What the desk asks of the chain about a code in hand.
trait Chain {
    /// The validators that signed for it, or `None` once no change waits to bring it.
    fn signers(&self, code: &BlobId) -> impl Future<Output = Result<Option<Vec<Vec<u8>>>>> + Send;

    /// Whether a program runs it or ran it just before.
    fn names(&self, code: &BlobId) -> bool;

    fn wasm(&self, code: &BlobId) -> Result<Option<Vec<u8>>>;
}

struct Asking<'a, E: Context> {
    source: &'a host::Source<'a, E>,
    listed: &'a Listed,
    time: u64,
}

impl<E: Context> Chain for Asking<'_, E> {
    async fn signers(&self, code: &BlobId) -> Result<Option<Vec<Vec<u8>>>> {
        Ok(self.source.signers(code, self.time, self.listed).await?)
    }

    fn names(&self, code: &BlobId) -> bool {
        self.source.names(code)
    }

    fn wasm(&self, code: &BlobId) -> Result<Option<Vec<u8>>> {
        Ok(self.source.code_module(code)?)
    }
}

struct Desk {
    images: PathBuf,
    prepare: Box<dyn Fn(Job) -> Preparation + Send>,
    engines: Vec<Recipe>,
    memory_bytes: u64,
    first: Lane,
    others: Lane,
    /// The codes prepared, each with the height its signature was last sent at.
    kept: BTreeMap<BlobId, Option<u64>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    First,
    Others,
}

const LANES: [Of; 2] = [Of::First, Of::Others];

impl Desk {
    fn new(images: PathBuf, prepare: impl Fn(Job) -> Preparation + Send + 'static) -> Desk {
        Desk {
            images,
            prepare: Box::new(prepare),
            engines: Vec::new(),
            memory_bytes: 0,
            first: Lane::default(),
            others: Lane::default(),
            kept: BTreeMap::new(),
        }
    }

    fn lane(&mut self, of: Of) -> &mut Lane {
        match of {
            Of::First => &mut self.first,
            Of::Others => &mut self.others,
        }
    }

    async fn ended(&mut self) -> (Of, Ended) {
        tokio::select! {
            ended = self.first.ended() => (Of::First, ended),
            ended = self.others.ended() => (Of::Others, ended),
        }
    }

    /// Whether what a lane's process came to lets the node go on at once: one the machine cut
    /// waits for the next block, so a machine that refuses is asked once a block.
    fn settle(&mut self, of: Of, ended: Ended, height: u64) -> bool {
        let lane = self.lane(of);
        lane.running = None;
        let past = match ended {
            Ended::Cut => {
                lane.turns.cut(height);
                return false;
            }
            Ended::Kept => None,
            Ended::Hopeless(past) => Some(past),
        };
        let Some(code) = lane.turns.running() else {
            return false;
        };
        self.forget(&code, height);
        let named = abi::hex(code.digest());
        match past {
            None => {
                self.kept.insert(code, None);
            }
            Some(Past::Memory) => {
                tracing::warn!(target: TARGET, event = "preparation_hopeless", reason = "past_the_bound", code = named, memory_bytes = self.memory_bytes, "a code cannot be prepared within the memory the network's validators allow; it waits until they allow more")
            }
            Some(Past::Stack) => {
                tracing::warn!(target: TARGET, event = "preparation_hopeless", reason = "past_the_stack", code = named, "a code's functions keep more on the stack than a run is given, so the node does not sign that it prepared it")
            }
            Some(Past::Compiler) => {
                tracing::warn!(target: TARGET, event = "preparation_hopeless", reason = "past_the_compiler", code = named, "this computer's compiler makes no module of a code that is valid, so the node does not sign that it prepared it")
            }
        }
        true
    }

    /// `code` is prepared, or cannot be, or is waited for no more: no lane has it any longer.
    fn forget(&mut self, code: &BlobId, height: u64) {
        for of in LANES {
            let lane = self.lane(of);
            if lane.turns.forget(code, height) {
                lane.running = None;
            }
        }
    }

    /// The processes to run from this block on, and the signatures to make now.
    async fn work(
        &mut self,
        preparing: &Preparing,
        chain: &impl Chain,
        holds: impl Fn(&[u8]) -> bool,
    ) -> Result<Vec<Owed>> {
        self.hear(preparing);
        for of in LANES {
            if preparing.moved {
                self.give_up_unwanted(of, preparing.height, chain).await?;
            }
            self.pass(of, preparing.height, chain).await?;
        }
        if preparing.moved {
            self.sweep(chain).await?;
        }
        self.owed(preparing, chain, holds).await
    }

    /// Removes what was compiled of each code that nothing on the chain names any longer. Such a
    /// code is prepared no more, so one that is asked for again is compiled again.
    async fn sweep(&mut self, chain: &impl Chain) -> Result<()> {
        let images = self.images.clone();
        let compiled = crate::offload(move || Runtime::kept_codes(&images)).await?;
        let mut unnamed = BTreeSet::new();
        for name in compiled {
            let Some(code) = blob::id_named(&name) else {
                continue;
            };
            let named = chain.names(&code) || chain.signers(&code).await?.is_some();
            if !named {
                self.kept.remove(&code);
                unnamed.insert(name);
            }
        }
        if unnamed.is_empty() {
            return Ok(());
        }
        let images = self.images.clone();
        crate::offload(move || Runtime::remove_kept(&images, &unnamed)).await
    }

    fn hear(&mut self, preparing: &Preparing) {
        if preparing.anew {
            self.engines = preparing.engines.clone();
            self.memory_bytes = preparing.memory_bytes;
            self.first = Lane::default();
            self.others = Lane::default();
            self.kept.clear();
        }
        for asked in &preparing.asked {
            if let Some(sent) = self.kept.get_mut(&asked.code) {
                *sent = None;
                continue;
            }
            let of = match asked.first {
                true => Of::First,
                false => Of::Others,
            };
            self.lane(of).turns.ask(asked.by, asked.code);
        }
    }

    async fn give_up_unwanted(&mut self, of: Of, height: u64, chain: &impl Chain) -> Result<()> {
        if let Some(code) = self.lane(of).turns.running()
            && chain.signers(&code).await?.is_none()
        {
            self.forget(&code, height);
        }
        Ok(())
    }

    async fn pass(&mut self, of: Of, height: u64, chain: &impl Chain) -> Result<()> {
        while let Turn::Passes(next) = self.lane(of).turns.at(height) {
            self.lane(of).running = None;
            let Some(code) = next else {
                return Ok(());
            };
            let cut = || std::future::ready(Ended::Cut).boxed();
            let (running, asked) = match chain.signers(&code).await {
                Ok(None) => {
                    self.forget(&code, height);
                    continue;
                }
                Ok(Some(_)) => match chain.wasm(&code) {
                    Ok(Some(wasm)) => ((self.prepare)(self.job(&code, wasm)), Ok(())),
                    Ok(None) => (cut(), Ok(())),
                    Err(error) => (cut(), Err(error)),
                },
                Err(error) => (cut(), Err(error)),
            };
            self.lane(of).running = Some(running);
            return asked;
        }
        Ok(())
    }

    fn job(&self, code: &BlobId, wasm: Vec<u8>) -> Job {
        Job {
            code: blob::name_of(code),
            engines: self.engines.clone(),
            memory_bytes: self.memory_bytes,
            wasm,
        }
    }

    /// The signatures to make now. The chain is asked about a code before its signature is sent,
    /// and once more when no block can carry that one any longer: the code is done with if it was
    /// carried, and signed again if not.
    async fn owed(
        &mut self,
        preparing: &Preparing,
        chain: &impl Chain,
        holds: impl Fn(&[u8]) -> bool,
    ) -> Result<Vec<Owed>> {
        let keys: Vec<&Vec<u8>> = (preparing.validators.iter())
            .filter(|key| preparing.counts && holds(key))
            .collect();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let lost = |sent: u64| preparing.height > sent + ANCHOR_WINDOW;
        let due = self.kept.iter().filter(|(_, sent)| sent.is_none_or(lost));
        let due: Vec<BlobId> = due.map(|(code, _)| *code).collect();
        let mut owed = Vec::new();
        for code in due {
            let signed = chain.signers(&code).await?;
            let unsigned: Vec<Owed> = signed.map_or_else(Vec::new, |signed| {
                let keys = keys.iter().filter(|key| !signed.contains(**key));
                keys.map(|key| Owed {
                    code,
                    key: key.to_vec(),
                })
                .collect()
            });
            if unsigned.is_empty() {
                self.kept.remove(&code);
            }
            owed.extend(unsigned);
        }
        for Owed { code, .. } in &owed {
            self.kept.insert(*code, Some(preparing.height));
        }
        Ok(owed)
    }
}
