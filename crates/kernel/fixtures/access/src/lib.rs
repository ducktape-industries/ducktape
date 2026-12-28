//! An access program for the kernel's tests: the lists owners set, checked by the role's
//! rules against the owners and defaults each program answers for its own keys, and the role's
//! queries answered from them.
use abi::ProgramId;
use abi::kernel::access::{Need, Ownership, Party};
use borsh::{BorshDeserialize, BorshSerialize};

#[derive(BorshSerialize, BorshDeserialize)]
pub enum Op {
    Check {
        program: ProgramId,
        actor: Vec<Party>,
        needs: Vec<Need>,
    },
    SetList {
        program: ProgramId,
        key: String,
        list: Option<Ownership>,
    },
    SetReaders {
        program: ProgramId,
        readers: Option<Vec<Vec<u8>>>,
    },
}

pub const READERS: &[u8] = b"read/";

pub fn list_key(program: &str, key: &str) -> Vec<u8> {
    format!("{program}/{key}").into_bytes()
}

pub fn readers_key(program: &str) -> Vec<u8> {
    [READERS, program.as_bytes()].concat()
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::carrier::access::{Readable, Reader};
    use abi::kernel::access::{Action, Need, Ownership, Party, Resource};
    use abi::{Env, Origin, Principal, ProgramId, Refusal, Scan, reason};
    use program::{Execute, Program, Query, Reads};

    use crate::{Op, READERS, list_key, readers_key};

    struct Access;

    fn actor_of(env: &Env) -> Vec<Party> {
        let account = match env.sender {
            Some(Principal::Account(number)) => Some(Party::Account(number)),
            Some(Principal::System) | None => None,
        };
        let program = match &env.origin {
            Origin::Program(program) => Some(Party::Program(program.clone())),
            Origin::External(_) | Origin::System => None,
        };
        account.into_iter().chain(program).collect()
    }

    fn allowed(ctx: &Execute, program: &str, key: &str, actor: &[Party]) -> Result<bool, Refusal> {
        for at in ancestors(key) {
            let set = ctx.record::<Ownership>(list_key(program, at))?;
            let Resource { owner, default } = ctx.resource(program, at)?;
            let Some(list) = set.or(default) else {
                continue;
            };
            return Ok(list.allows(owner.as_ref(), actor));
        }
        Ok(true)
    }

    fn ancestors(key: &str) -> impl Iterator<Item = &str> {
        let cuts = key.match_indices('/').map(|(at, _)| at).collect::<Vec<_>>();
        std::iter::once(key)
            .chain(cuts.into_iter().rev().map(|at| &key[..at]))
            .filter(|at| !at.is_empty() && !at.ends_with('/'))
    }

    fn check(ctx: &mut Execute, program: &str, actor: &[Party], need: Need) -> Result<(), Refusal> {
        if !allowed(ctx, program, &need.key, actor)? {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("{actor:?} may not act on {program}'s {}", need.key),
            ));
        }
        match need.action {
            Action::Write => {}
            Action::Delete => {
                let key = list_key(program, &need.key);
                let mut under = key.clone();
                under.push(b'/');
                for entry in ctx.scan(Scan::prefix(&under)) {
                    ctx.delete(entry.key);
                }
                ctx.delete(key);
            }
        }
        Ok(())
    }

    fn set_list(
        ctx: &mut Execute,
        env: &Env,
        program: &str,
        key: &str,
        list: Option<Ownership>,
    ) -> Result<(), Refusal> {
        let Resource { owner, .. } = ctx.resource(program, key)?;
        let owns = owner.is_some_and(|owner| actor_of(env).contains(&owner));
        if !owns {
            return Err(Refusal::new(reason::UNAUTHORIZED, "only its owner"));
        }
        let at = list_key(program, key);
        match list {
            Some(list) => ctx.put(at, &list),
            None => ctx.delete(at),
        }
        Ok(())
    }

    fn set_readers(ctx: &mut Execute, program: &str, readers: Option<Vec<Vec<u8>>>) {
        match readers {
            Some(readers) => ctx.put(readers_key(program), &readers),
            None => ctx.delete(readers_key(program)),
        }
    }

    fn readable(ctx: &mut Query, reader: Reader) -> Result<Readable, Refusal> {
        let key = match reader {
            Reader::Key(key) => key,
            Reader::Account(_) => Vec::new(),
        };
        let unread = ctx
            .records::<Vec<Vec<u8>>>(Scan::prefix(READERS))?
            .into_iter()
            .filter(|(_, readers)| !readers.contains(&key))
            .map(|(at, _)| String::from_utf8_lossy(&at[READERS.len()..]).into_owned())
            .collect();
        Ok(Readable {
            account: None,
            unread,
        })
    }

    impl Program for Access {
        /// `params` hold the read lists it starts with, none where they are empty.
        fn init(ctx: &mut Execute, _env: &Env, params: &[u8]) -> Result<(), Refusal> {
            let lists: Vec<(ProgramId, Vec<Vec<u8>>)> = match params.is_empty() {
                true => Vec::new(),
                false => abi::decode(params)?,
            };
            for (program, readers) in lists {
                set_readers(ctx, &program, Some(readers));
            }
            Ok(())
        }

        fn kernel(ctx: &mut Execute, env: &Env, ask: abi::kernel::Ask) -> Result<(), Refusal> {
            Self::execute(ctx, env, &ask.inner())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            match abi::decode(payload)? {
                Op::Check {
                    program,
                    actor,
                    needs,
                } => {
                    if env.origin != Origin::System {
                        return Err(Refusal::new(reason::UNAUTHORIZED, "the kernel's"));
                    }
                    for need in needs {
                        check(ctx, &program, &actor, need)?;
                    }
                    Ok(())
                }
                Op::SetList { program, key, list } => set_list(ctx, env, &program, &key, list),
                Op::SetReaders { program, readers } => {
                    set_readers(ctx, &program, readers);
                    Ok(())
                }
            }
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn read(ctx: &mut Query, _env: &Env, read: abi::carrier::Read) -> Result<(), Refusal> {
            let abi::carrier::Read::Access(abi::carrier::access::Read::Readable { reader }) = read
            else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "access answers only its own reads",
                ));
            };
            let answer = abi::carrier::access::Answer::Readable(readable(ctx, reader)?);
            ctx.respond(abi::encode(&abi::carrier::Answer::Access(answer)));
            Ok(())
        }

        fn query(_ctx: &mut Query, _env: &Env, _request: &[u8]) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "the fixture access answers no query",
            ))
        }
    }

    program::program!(Access);
}
