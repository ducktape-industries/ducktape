//! What a node and the session process it confines say to each other over the process's stdin
//! and stdout: each message a `u32` little-endian length, then its borsh.

use abi::session::{Input, Log, Write};
use abi::{CryptoOp, HostReply, ProgramId, Root};
use borsh::{BorshDeserialize, BorshSerialize};
use runtime::{Limits, Runtime};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::{Engine, Replayed, State};

/// What the node asks the session process.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Ask {
    /// Load `code` for `program` on `network` within `limits` over `state`; answered
    /// [`Answer::Started`] with the state's root.
    Start {
        code: Vec<u8>,
        network: Vec<u8>,
        program: ProgramId,
        fuel: Option<u64>,
        memory_bytes: Option<u64>,
        state: Vec<(Vec<u8>, Vec<u8>)>,
    },
    /// Run one tick; answered [`Answer::Stepped`].
    Step { tick: u64, inputs: Vec<Input> },
    /// Run `log` again under `code` from its snapshot, which must have `prev_root`; answered
    /// [`Answer::Replayed`], leaving a started session as it was.
    Replay {
        code: Vec<u8>,
        network: Vec<u8>,
        program: ProgramId,
        fuel: Option<u64>,
        memory_bytes: Option<u64>,
        prev_root: Root,
        log: Log,
    },
}

/// What the session process answers, one per ask.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Answer {
    Started {
        root: Root,
    },
    Stepped {
        writes: Vec<Write>,
        root: Root,
    },
    Replayed(Replayed),
    /// The ask could not be served: the code did not load, or a step came before a start.
    Failed(String),
}

/// The most one message carries: a session's whole state rides a start.
pub const MAX_MESSAGE: u32 = abi::BLOCK_BYTES as u32;

pub async fn send<W: AsyncWrite + Unpin, T: BorshSerialize>(
    writer: &mut W,
    message: &T,
) -> std::io::Result<()> {
    let bytes = abi::encode(message);
    writer.write_u32_le(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// The next message, or `None` once the other side closed.
pub async fn receive<R: AsyncRead + Unpin, T: BorshDeserialize>(
    reader: &mut R,
) -> std::io::Result<Option<T>> {
    let len = match reader.read_u32_le().await {
        Ok(len) => len,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    };
    if len > MAX_MESSAGE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a session message over its bound",
        ));
    }
    let mut bytes = vec![0; len as usize];
    reader.read_exact(&mut bytes).await?;
    abi::decode(&bytes)
        .map(Some)
        .map_err(|fault| std::io::Error::new(std::io::ErrorKind::InvalidData, fault.sentence))
}

/// The session process: answers each ask on `reader` on `writer` until the node closes it.
pub async fn serve<R, W>(
    reader: &mut R,
    writer: &mut W,
    crypto: fn(CryptoOp) -> HostReply,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut engine: Option<Engine> = None;
    while let Some(ask) = receive::<_, Ask>(reader).await? {
        let answer = match ask {
            Ask::Start {
                code,
                network,
                program,
                fuel,
                memory_bytes,
                state,
            } => started(
                &mut engine,
                code,
                network,
                program,
                Limits { fuel, memory_bytes },
                state,
                crypto,
            ),
            Ask::Step { tick, inputs } => match engine.as_mut() {
                None => Answer::Failed("a step before a start".into()),
                Some(engine) => {
                    let stepped = engine.step(tick, &inputs).await;
                    Answer::Stepped {
                        writes: stepped.writes,
                        root: stepped.root,
                    }
                }
            },
            Ask::Replay {
                code,
                network,
                program,
                fuel,
                memory_bytes,
                prev_root,
                log,
            } => {
                let limits = Limits { fuel, memory_bytes };
                let state = log.snapshot.iter().cloned().collect();
                match loaded(&code, network, program, limits, state, crypto) {
                    Ok(replaying) => {
                        Answer::Replayed(crate::replay(replaying, prev_root, &log).await)
                    }
                    Err(why) => Answer::Failed(why),
                }
            }
        };
        send(writer, &answer).await?;
    }
    Ok(())
}

fn started(
    engine: &mut Option<Engine>,
    code: Vec<u8>,
    network: Vec<u8>,
    program: ProgramId,
    limits: Limits,
    state: Vec<(Vec<u8>, Vec<u8>)>,
    crypto: fn(CryptoOp) -> HostReply,
) -> Answer {
    match loaded(
        &code,
        network,
        program,
        limits,
        state.into_iter().collect(),
        crypto,
    ) {
        Ok(started) => {
            let root = started.root();
            *engine = Some(started);
            Answer::Started { root }
        }
        Err(why) => Answer::Failed(why),
    }
}

fn loaded(
    code: &[u8],
    network: Vec<u8>,
    program: ProgramId,
    limits: Limits,
    state: State,
    crypto: fn(CryptoOp) -> HostReply,
) -> Result<Engine, String> {
    let runtime = Runtime::counted(limits);
    let code = runtime.load(code).map_err(|fault| fault.to_string())?;
    Ok(Engine::new(runtime, code, network, program, crypto, state))
}
