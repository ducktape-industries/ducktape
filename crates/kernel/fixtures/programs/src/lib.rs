use abi::section::schema;
use abi::{BlobId, ProgramId, kernel::programs};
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
    /// Of how many codes at once it tells who prepared them, or none for a build that knows no
    /// such question.
    Tells(Option<u64>),
    /// The programs whose changes land as one from now on, a set of them each. A build never sent
    /// this knows no such question.
    LandAsOne(Vec<Vec<ProgramId>>),
    /// It knows the question of what lands as one, and cannot answer it for any block.
    LoseSets,
    HoldRenames,
}

pub const ROLES: &[u8] = b"roles";
pub const FOUNDING: &[u8] = b"founding";
pub const LANDS: &[u8] = b"lands";
pub const TELLS: &[u8] = b"tells";
pub const AS_ONE: &[u8] = b"as one";
pub const HOLDS_RENAMES: &[u8] = b"holds";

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

pub fn signed_key(code: &BlobId) -> Vec<u8> {
    [b"s/", code.digest(), b"/"].concat()
}

pub fn waiting_key(place: &programs::Place) -> Vec<u8> {
    let (asked, due, program) = place;
    format!("w/{asked:020}/{due:020}/{program}").into_bytes()
}

pub fn told_key(height: u64) -> Vec<u8> {
    format!("t/{height:020}").into_bytes()
}

pub fn interface() -> std::io::Result<Vec<u8>> {
    borsh::to_vec(
        &schema::interface::<Change, programs::Read, programs::Reply>("programs", &[], &[]),
    )
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::{
        BlobId, Env, Origin, Principal, ProgramId, Refusal, Roles, Scan, carrier, kernel::programs,
        reason,
    };
    use program::{Execute, Program, Query, Reads};

    use crate::{
        AS_ONE, Change, FOUNDING, HOLDS_RENAMES, LANDS, ROLES, TELLS, hook_key, key, leave_key,
        rename_key, signed_key, told_key, waiting_key,
    };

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

    const PAGE: usize = 2;

    fn named(ctx: &mut Query) -> Result<Vec<programs::Entry>, Refusal> {
        let rows = ctx.scan(Scan::prefix(b"p/")).into_iter();
        rows.map(|row| abi::decode(&row.value)).collect()
    }

    fn prepared(ctx: &mut Query, codes: Vec<BlobId>) -> Result<programs::Reply, Refusal> {
        let most: Option<u64> = ctx.record(TELLS)?.flatten();
        let tells = most.is_some_and(|most| codes.len() as u64 <= most);
        if !tells {
            return Err(program::kernel_unasked(&programs::Read::Prepared(codes)));
        }
        let mut brought = Vec::new();
        for row in ctx.scan(Scan::prefix(b"w/")) {
            let waiting: programs::Waiting = abi::decode(&row.value)?;
            brought.push(waiting.code);
        }
        let told = codes.iter().map(|code| {
            let prefix = signed_key(code);
            let signed = ctx.scan(Scan::prefix(&prefix)).into_iter();
            let signed = signed.map(|row| row.key[prefix.len()..].to_vec()).collect();
            brought.contains(code).then_some(signed)
        });
        Ok(programs::Reply::Prepared(told.collect()))
    }

    fn as_one(ctx: &mut Query, height: u64) -> Result<programs::Reply, Refusal> {
        let sets: Option<Option<Vec<Vec<ProgramId>>>> = ctx.record(AS_ONE)?;
        let Some(sets) = sets else {
            return Err(program::kernel_unasked(&programs::Read::AsOne(height)));
        };
        if height == 0 {
            return Ok(programs::Reply::AsOne(Vec::new()));
        }
        let lost = || Refusal::new(reason::NOT_YET, "the sets are lost");
        sets.map(programs::Reply::AsOne).ok_or_else(lost)
    }

    fn waiting(
        ctx: &mut Query,
        after: Option<programs::Place>,
    ) -> Result<programs::Reply, Refusal> {
        let mut rows = Scan::prefix(b"w/");
        if let Some(after) = after {
            rows = rows.after(waiting_key(&after));
        }
        let rows = ctx.scan(rows).into_iter().take(PAGE);
        let page: Result<_, Refusal> = rows.map(|row| abi::decode(&row.value)).collect();
        page.map(programs::Reply::Waiting)
    }

    fn asked_for(ctx: &mut Execute, env: &Env, entry: &programs::Entry) -> Result<(), Refusal> {
        for row in ctx.scan(Scan::prefix(b"w/")) {
            let waiting: programs::Waiting = abi::decode(&row.value)?;
            if waiting.place.2 == entry.program {
                ctx.delete(row.key);
            }
        }
        let by = match env.sender {
            Some(Principal::Account(account)) => Some(account),
            _ => None,
        };
        let waiting = programs::Waiting {
            place: (env.height, env.height + 1, entry.program.clone()),
            code: entry.code,
            by,
        };
        ctx.put(waiting_key(&waiting.place), &waiting);
        Ok(())
    }

    fn landed(ctx: &mut Execute, height: u64, open: &[ProgramId]) -> Result<(), Refusal> {
        for row in ctx.scan(Scan::prefix(b"w/")) {
            let waiting: programs::Waiting = abi::decode(&row.value)?;
            let (_, due, program) = &waiting.place;
            let landed = *due <= height && !open.contains(program);
            if landed {
                ctx.delete(row.key);
            }
        }
        Ok(())
    }

    struct Programs;

    impl Program for Programs {
        fn kernel(ctx: &mut Execute, env: &Env, ask: abi::kernel::Ask) -> Result<(), Refusal> {
            let from_the_kernel = env.origin == Origin::System;
            match ask {
                abi::kernel::Ask::Programs(told) if from_the_kernel => {
                    ctx.put(told_key(env.height), &told);
                    let programs::Ask::Landed { refused, waits, .. } = told else {
                        return Ok(());
                    };
                    let refused = refused.into_iter().map(|(program, _)| program);
                    let open: Vec<ProgramId> = refused.chain(waits).collect();
                    landed(ctx, env.height, &open)
                }
                other => Err(program::kernel_unasked(&other)),
            }
        }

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

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            let change = abi::decode(payload)?;
            let lands_at_once = !matches!(change, Change::Leave { .. });
            if lands_at_once {
                ctx.put(LANDS, &(env.height + 1));
            }
            match change {
                Change::Set(entry) => {
                    asked_for(ctx, env, &entry)?;
                    ctx.set(key(&entry.program), abi::encode(&entry));
                }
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
                Change::Tells(most) => ctx.put(TELLS, &most),
                Change::LandAsOne(sets) => ctx.put(AS_ONE, &Some(sets)),
                Change::LoseSets => ctx.put(AS_ONE, &None::<Vec<Vec<ProgramId>>>),
                Change::HoldRenames => ctx.set(HOLDS_RENAMES, Vec::new()),
            }
            Ok(())
        }

        fn carrier(ctx: &mut Execute, env: &Env, act: carrier::Act) -> Result<(), Refusal> {
            match (act, &env.origin) {
                (
                    carrier::Act::Programs(carrier::programs::Act::Prepared { code }),
                    Origin::External(key),
                ) => {
                    ctx.set([signed_key(&code), key.clone()].concat(), Vec::new());
                    Ok(())
                }
                (other, _) => Err(program::carrier_unasked(&other)),
            }
        }

        fn carrier_access(
            _ctx: &mut Query,
            _env: &Env,
            _act: &carrier::Act,
        ) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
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
                    let named = named(ctx)?.into_iter();
                    programs::Reply::Programs(named.filter(|entry| !left(entry)).collect())
                }
                programs::Read::Lands(height) => programs::Reply::Lands(
                    leaving(ctx)?
                        .into_iter()
                        .filter(|(_, at, told)| *told && *at >= height)
                        .map(|(_, at, _)| at)
                        .chain(ctx.record(LANDS)?.filter(|at| *at >= height))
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
                programs::Read::Renames(_) if ctx.get(HOLDS_RENAMES).is_some() => {
                    return Err(Refusal::new(reason::NOT_YET, "the renames are held"));
                }
                programs::Read::Renames(_) => programs::Reply::Renames(
                    ctx.scan(Scan::prefix(b"r/"))
                        .into_iter()
                        .map(|entry| {
                            let from = String::from_utf8_lossy(&entry.key[2..]).into_owned();
                            (from, String::from_utf8_lossy(&entry.value).into_owned())
                        })
                        .collect(),
                ),
                programs::Read::Prepared(codes) => prepared(ctx, codes)?,
                programs::Read::Waiting(after) => waiting(ctx, after)?,
                programs::Read::AsOne(height) => as_one(ctx, height)?,
                other => return Err(program::kernel_unasked(&other)),
            };
            ctx.respond(abi::encode(&reply));
            Ok(())
        }
    }

    program::program!(Programs);
}
