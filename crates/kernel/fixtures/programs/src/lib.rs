use abi::section::schema;
use abi::{ProgramId, kernel::programs};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Change {
    Set(programs::Entry),
    Remove(ProgramId),
    Hook(ProgramId),
    Unhook(ProgramId),
    Fill {
        role: String,
        program: Option<ProgramId>,
    },
    Rename {
        from: ProgramId,
        to: ProgramId,
    },
    Leave {
        program: ProgramId,
        height: u64,
        told: bool,
    },
}

pub const ROLES: &[u8] = b"roles";
pub const FOUNDING: &[u8] = b"founding";

pub fn key(program: &str) -> Vec<u8> {
    format!("p/{program}").into_bytes()
}

pub fn hook_key(program: &str) -> Vec<u8> {
    format!("h/{program}").into_bytes()
}

pub fn rename_key(program: &str) -> Vec<u8> {
    format!("r/{program}").into_bytes()
}

pub fn leave_key(program: &str) -> Vec<u8> {
    format!("l/{program}").into_bytes()
}

pub fn interface() -> std::io::Result<Vec<u8>> {
    borsh::to_vec(
        &schema::interface::<Change, programs::Read, programs::Reply>("programs", &[], &[]),
    )
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::{Env, ProgramId, Refusal, Roles, Scan, kernel::programs, reason};
    use program::{Execute, Program, Query, Reads};

    use crate::{Change, FOUNDING, ROLES, hook_key, key, leave_key, rename_key};

    fn refill(
        ctx: &mut Execute,
        keep: impl Fn(&str, &ProgramId) -> bool,
        add: Option<(String, ProgramId)>,
    ) -> Result<(), Refusal> {
        let roles: Roles = ctx.record(ROLES)?.unwrap_or_default();
        let roles: Roles = roles
            .iter()
            .filter(|(role, program)| keep(role, program))
            .map(|(role, program)| (role.to_owned(), program.clone()))
            .chain(add)
            .collect();
        ctx.put(ROLES, &roles);
        Ok(())
    }

    fn leaving(ctx: &mut Query) -> Result<Vec<(ProgramId, u64, bool)>, Refusal> {
        ctx.scan(Scan::prefix(b"l/"))
            .into_iter()
            .map(|entry| {
                let (height, told): (u64, bool) = abi::decode(&entry.value)?;
                let program = String::from_utf8_lossy(&entry.key[2..]).into_owned();
                Ok((program, height, told))
            })
            .collect()
    }

    struct Programs;

    impl Program for Programs {
        fn kernel_read(ctx: &mut Query, env: &Env, read: abi::kernel::Read) -> Result<(), Refusal> {
            Self::query(ctx, env, &read.inner())
        }

        fn init(ctx: &mut Execute, _env: &Env, params: &[u8]) -> Result<(), Refusal> {
            let genesis: programs::Genesis = abi::decode(params)?;
            for entry in genesis.programs {
                ctx.set(key(&entry.program), abi::encode(&entry));
            }
            for hook in genesis.hooks {
                ctx.set(hook_key(&hook), Vec::new());
            }
            ctx.put(ROLES, &genesis.roles);
            ctx.put(FOUNDING, &(genesis.blobs, genesis.founder, genesis.params));
            Ok(())
        }

        fn execute(ctx: &mut Execute, _env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            match abi::decode(payload)? {
                Change::Set(entry) => ctx.set(key(&entry.program), abi::encode(&entry)),
                Change::Remove(program) => {
                    ctx.delete(key(&program));
                    refill(ctx, |_, named| *named != program, None)?;
                }
                Change::Hook(program) => ctx.set(hook_key(&program), Vec::new()),
                Change::Unhook(program) => ctx.delete(hook_key(&program)),
                Change::Fill { role, program } => {
                    let row = program.map(|program| (role.clone(), program));
                    refill(ctx, |named, _| named != role, row)?;
                }
                Change::Rename { from, to } => {
                    let Some(bytes) = ctx.get(&key(&from)) else {
                        return Err(Refusal::new(reason::NOT_FOUND, from));
                    };
                    let mut entry: programs::Entry = abi::decode(&bytes)?;
                    entry.program = to.clone();
                    ctx.delete(key(&from));
                    ctx.set(key(&to), abi::encode(&entry));
                    ctx.set(rename_key(&from), to.into_bytes());
                }
                Change::Leave {
                    program,
                    height,
                    told,
                } => ctx.set(leave_key(&program), abi::encode(&(height, told))),
            }
            Ok(())
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn query(ctx: &mut Query, _env: &Env, request: &[u8]) -> Result<(), Refusal> {
            let reply = match abi::decode(request)? {
                programs::Read::At(height) => {
                    let leaving = leaving(ctx)?;
                    let left = |entry: &programs::Entry| {
                        leaving
                            .iter()
                            .any(|(program, at, _)| *program == entry.program && *at <= height)
                    };
                    programs::Reply::Programs(
                        ctx.scan(Scan::prefix(b"p/"))
                            .into_iter()
                            .map(|entry| abi::decode(&entry.value))
                            .collect::<Result<Vec<programs::Entry>, Refusal>>()?
                            .into_iter()
                            .filter(|entry| !left(entry))
                            .collect(),
                    )
                }
                programs::Read::Lands(height) => programs::Reply::Lands(
                    leaving(ctx)?
                        .into_iter()
                        .filter(|(_, at, told)| *told && *at >= height)
                        .map(|(_, at, _)| at)
                        .min(),
                ),
                programs::Read::Roles => {
                    programs::Reply::Roles(ctx.record(ROLES)?.unwrap_or_default())
                }
                programs::Read::Hooks(_) => programs::Reply::Hooks(
                    ctx.scan(Scan::prefix(b"h/"))
                        .into_iter()
                        .map(|entry| String::from_utf8_lossy(&entry.key[2..]).into_owned())
                        .collect(),
                ),
                programs::Read::Renames(_) => programs::Reply::Renames(
                    ctx.scan(Scan::prefix(b"r/"))
                        .into_iter()
                        .map(|entry| {
                            let from = String::from_utf8_lossy(&entry.key[2..]).into_owned();
                            (from, String::from_utf8_lossy(&entry.value).into_owned())
                        })
                        .collect(),
                ),
                other => return Err(program::kernel_unasked(&other)),
            };
            ctx.respond(abi::encode(&reply));
            Ok(())
        }
    }

    program::program!(Programs);
}
