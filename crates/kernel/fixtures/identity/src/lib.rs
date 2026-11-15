//! The identity role as the kernel asks it, over a table of keys: founded
//! with the keys each account holds (`Vec<(key, account)>`), and a signed
//! execute adds one more holding. The system's `RegisterProgram` gives a
//! program the next account from [`PROGRAMS_FROM`], refused while the key
//! `#closed/<program>` holds a nonzero number. A program runs the account the key
//! `#runs/<program>` holds, and the crosspond role's program every account from
//! `identity::FOREIGN` up. It keeps no profiles and issues no foreign accounts.

/// The first account number a program is given.
pub const PROGRAMS_FROM: u64 = 1000;

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::role::access::{Need, Resource};
    use abi::{Env, Origin, Refusal, reason, role::identity};
    use program::{Execute, Program, Query, Reads};

    const NEXT: &[u8] = b"#next";

    fn program_key(program: &str) -> Vec<u8> {
        [b"#program/", program.as_bytes()].concat()
    }

    fn rename(ctx: &mut Execute, from: &str, to: &str) -> Result<(), Refusal> {
        let closed: Option<u64> = ctx.record([b"#closed/", from.as_bytes()].concat())?;
        if closed.is_some_and(|number| number != 0) {
            return Err(Refusal::new("closed", from));
        }
        let Some(number) = ctx.get(&program_key(from)) else {
            return Err(Refusal::new(reason::NOT_FOUND, from));
        };
        ctx.delete(program_key(from));
        ctx.set(program_key(to), number);
        Ok(())
    }

    struct Identity;

    impl Program for Identity {
        fn kernel(ctx: &mut Execute, env: &Env, ask: abi::kernel::Ask) -> Result<(), Refusal> {
            Self::execute(ctx, env, &ask.inner())
        }

        fn kernel_read(ctx: &mut Query, env: &Env, read: abi::kernel::Read) -> Result<(), Refusal> {
            Self::query(ctx, env, &read.inner())
        }

        fn init(ctx: &mut Execute, _env: &Env, params: &[u8]) -> Result<(), Refusal> {
            let held: Vec<(Vec<u8>, identity::AccountNumber)> = abi::decode(params)?;
            for (key, account) in held {
                ctx.set(key, abi::encode(&account));
            }
            Ok(())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            if env.origin == Origin::System {
                let program = match abi::decode(payload)? {
                    identity::Op::RegisterProgram { program } => program,
                    identity::Op::RenameProgram { from, to } => return rename(ctx, &from, &to),
                    identity::Op::Foreign { .. } => {
                        return Err(Refusal::new(
                            reason::UNSUPPORTED,
                            "no foreign accounts here",
                        ));
                    }
                };
                let closed: Option<u64> = ctx.record([b"#closed/", program.as_bytes()].concat())?;
                if closed.is_some_and(|number| number != 0) {
                    return Err(Refusal::new("closed", program));
                }
                let key = program_key(&program);
                if ctx.get(&key).is_none() {
                    let number: u64 = ctx.record(NEXT)?.unwrap_or(super::PROGRAMS_FROM);
                    ctx.put(NEXT, &(number + 1));
                    ctx.put(key, &number);
                }
                return Ok(());
            }
            let (key, account): (Vec<u8>, identity::AccountNumber) = abi::decode(payload)?;
            ctx.set(key, abi::encode(&account));
            if account == identity::AccountNumber::MAX {
                return Err(Refusal::new(
                    reason::INVALID_INPUT,
                    "no account is numbered so",
                ));
            }
            Ok(())
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn read(ctx: &mut Query, _env: &Env, read: abi::carrier::Read) -> Result<(), Refusal> {
            use abi::carrier::identity::{Answer, Read};
            let abi::carrier::Read::Identity(read) = read else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "identity answers only its own reads",
                ));
            };
            let key = match read {
                Read::Account(key) => key,
                Read::OfProgram(program) => program_key(&program),
                Read::OfForeign { .. } => {
                    return Err(Refusal::new(
                        reason::UNSUPPORTED,
                        "this identity names no one",
                    ));
                }
            };
            let account = ctx.get(&key).map(|bytes| abi::decode(&bytes)).transpose()?;
            let answer = abi::carrier::Answer::Identity(Answer::Account(account));
            ctx.respond(abi::encode(&answer));
            Ok(())
        }

        fn query(ctx: &mut Query, env: &Env, request: &[u8]) -> Result<(), Refusal> {
            let key = match abi::decode(request)? {
                identity::Query::Account(key) => key,
                identity::Query::OfProgram(program) => program_key(&program),
                identity::Query::Runs { program, account } => {
                    let runs: Option<u64> = ctx.record([b"#runs/", program.as_bytes()].concat())?;
                    let crosspond = env.roles.get(abi::role::CROSSPOND) == Some(&program);
                    let foreign = crosspond && account >= identity::FOREIGN;
                    if runs != Some(account) && !foreign {
                        return Err(Refusal::new(reason::UNAUTHORIZED, program));
                    }
                    ctx.respond(abi::encode(&identity::Reply::Account(Some(account))));
                    return Ok(());
                }
                identity::Query::Profile(_)
                | identity::Query::Profiles { .. }
                | identity::Query::OfForeign { .. } => {
                    return Err(Refusal::new(
                        reason::UNSUPPORTED,
                        "this identity names no one",
                    ));
                }
            };
            let account = ctx.get(&key).map(|bytes| abi::decode(&bytes)).transpose()?;
            ctx.respond(abi::encode(&identity::Reply::Account(account)));
            Ok(())
        }
    }

    program::program!(Identity);
}
