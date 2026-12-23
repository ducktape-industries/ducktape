// A validators program for the kernel's tests: it speaks the role's ops with no rules. Anyone
// enrolls as a resident, and any one vote enacts a promotion, a demotion or a removal at once,
// sends the halo role its op, sets which queries the network answers, or writes the rows it names.

pub const VALIDATORS: &[u8] = b"validators";
pub const RESIDENTS: &[u8] = b"residents";
pub const QUERIES: &[u8] = b"queries";
pub const HALOLESS: &[u8] = b"haloless";
pub const SETTINGS: &[u8] = b"settings";

use abi::carrier::valset::Invite;
use abi::kernel::validators::{QueryPolicy, Read, Reply};
use abi::section::schema;
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Op {
    Enroll {
        address: Option<String>,
        halo: String,
        invite: Option<Invite>,
    },
    Leave,
    Vote(Motion),
    SetHalo {
        halo: String,
    },
    ClearHalo,
}

#[derive(BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Motion {
    Promote { key: Vec<u8> },
    Demote { key: Vec<u8> },
    Remove { key: Vec<u8> },
    Door { open: bool },
    Role { role: String, op: Vec<u8> },
    Queries { policy: QueryPolicy },
    Write { rows: Vec<(Vec<u8>, Vec<u8>)> },
}

#[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Voted {
    Counted { votes: u64, needed: u64 },
    Enacted,
}

pub fn interface() -> std::io::Result<Vec<u8>> {
    let returning = [schema::returns::<Voted>("Vote")];
    borsh::to_vec(&schema::interface::<Op, Read, Reply>(
        "valset",
        &returning,
        &[],
    ))
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::kernel::validators::{Genesis, Member, QueryPolicy, Read as Ask, Reply};
    use abi::{Env, Origin, Refusal, reason};
    use program::{Execute, Program, Query, Reads};

    use crate::{HALOLESS, Motion, Op, QUERIES, RESIDENTS, SETTINGS, VALIDATORS, Voted};

    struct Valset;

    struct Roster {
        validators: Vec<Member>,
        residents: Vec<Member>,
        queries: QueryPolicy,
        haloless: Vec<Vec<u8>>,
    }

    impl Roster {
        fn read(ctx: &impl Reads) -> Result<Roster, Refusal> {
            let list = |key| match ctx.get(key) {
                Some(bytes) => abi::decode(&bytes),
                None => Ok(Vec::new()),
            };
            Ok(Roster {
                validators: list(VALIDATORS)?,
                residents: list(RESIDENTS)?,
                queries: policy(ctx)?,
                haloless: haloless(ctx)?,
            })
        }

        fn write(&self, ctx: &mut Execute) {
            ctx.set(VALIDATORS, abi::encode(&self.validators));
            ctx.set(RESIDENTS, abi::encode(&self.residents));
            ctx.set(QUERIES, abi::encode(&self.queries));
            ctx.set(HALOLESS, abi::encode(&self.haloless));
        }

        fn take(&mut self, key: &[u8]) -> Option<Member> {
            let held = |list: &mut Vec<Member>| {
                let at = list.iter().position(|member| member.key == key)?;
                Some(list.remove(at))
            };
            held(&mut self.validators).or_else(|| held(&mut self.residents))
        }

        fn enroll(&mut self, key: Vec<u8>, address: Option<String>, halo: String) {
            self.haloless.retain(|held| *held != key);
            match self.member(&key) {
                Some(member) => {
                    member.address = address;
                    member.halo = halo;
                }
                None => self.residents.push(Member { key, address, halo }),
            }
        }

        fn member(&mut self, key: &[u8]) -> Option<&mut Member> {
            self.validators
                .iter_mut()
                .chain(self.residents.iter_mut())
                .find(|member| member.key == key)
        }

        fn enact(&mut self, motion: Motion) -> Result<Effect, Refusal> {
            match motion {
                Motion::Promote { key } => {
                    let member = self.take(&key).ok_or_else(not_a_member)?;
                    self.validators.push(member);
                }
                Motion::Demote { key } => {
                    let member = self.take(&key).ok_or_else(not_a_member)?;
                    self.residents.push(member);
                }
                Motion::Remove { key } => {
                    self.take(&key).ok_or_else(not_a_member)?;
                    self.haloless.retain(|held| *held != key);
                }
                Motion::Role { role, op } => return Ok(Effect::Forwarded { role, op }),
                Motion::Write { rows } => return Ok(Effect::Written { rows }),
                Motion::Queries { policy } => self.queries = policy,
                Motion::Door { .. } => {
                    return Err(Refusal::new(
                        reason::UNSUPPORTED,
                        "the fixture valset has no door",
                    ));
                }
            }
            Ok(Effect::Seated)
        }
    }

    fn haloless(ctx: &impl Reads) -> Result<Vec<Vec<u8>>, Refusal> {
        match ctx.get(HALOLESS) {
            Some(bytes) => abi::decode(&bytes),
            None => Ok(Vec::new()),
        }
    }

    fn policy(ctx: &impl Reads) -> Result<QueryPolicy, Refusal> {
        let held = ctx.get(QUERIES).ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                "the fixture valset holds no query policy",
            )
        })?;
        abi::decode(&held)
    }

    enum Effect {
        Seated,
        Forwarded { role: String, op: Vec<u8> },
        Written { rows: Vec<(Vec<u8>, Vec<u8>)> },
    }

    fn not_a_member() -> Refusal {
        Refusal::new(reason::NOT_FOUND, "the key is not a member")
    }

    impl Program for Valset {
        fn kernel_read(ctx: &mut Query, env: &Env, read: abi::kernel::Read) -> Result<(), Refusal> {
            Self::query(ctx, env, &read.inner())
        }

        fn init(ctx: &mut Execute, _env: &Env, params: &[u8]) -> Result<(), Refusal> {
            type Founding = ([u8; 32], u64, u64);
            type Settings = std::collections::BTreeMap<String, Vec<u8>>;
            let (genesis, founding) = match abi::decode::<(Genesis, Founding, Settings)>(params) {
                Ok((genesis, founding, settings)) => {
                    ctx.set(SETTINGS, abi::encode(&settings));
                    (genesis, founding)
                }
                Err(_) => abi::decode::<(Genesis, Founding)>(params)?,
            };
            ctx.set(b"protocol/start", abi::encode(&(0u8, founding)));
            ctx.set(VALIDATORS, abi::encode(&genesis.validators));
            ctx.set(QUERIES, abi::encode(&genesis.queries));
            Ok(())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            let completed = matches!(env.cause, abi::Cause::Completion { .. });
            if completed {
                return Ok(());
            }
            let Origin::External(signer) = &env.origin else {
                return Err(Refusal::new(reason::UNAUTHORIZED, "a key signs every op"));
            };
            let mut roster = Roster::read(ctx)?;
            match abi::decode(payload)? {
                Op::Enroll { address, halo, .. } => {
                    let introduced = halo.is_empty();
                    roster.enroll(signer.clone(), address, halo);
                    roster.haloless.retain(|held| held != signer);
                    if introduced {
                        roster.haloless.push(signer.clone());
                    }
                }
                Op::SetHalo { halo } => {
                    let member = roster.member(signer).ok_or_else(not_a_member)?;
                    member.halo = halo;
                    roster.haloless.retain(|held| held != signer);
                }
                Op::Leave => {
                    roster.take(signer).ok_or_else(not_a_member)?;
                    roster.haloless.retain(|held| held != signer);
                }
                Op::ClearHalo => {
                    roster.member(signer).ok_or_else(not_a_member)?;
                    let cleared = roster.haloless.contains(signer);
                    if !cleared {
                        roster.haloless.push(signer.clone());
                    }
                }
                Op::Vote(motion) => {
                    match roster.enact(motion)? {
                        Effect::Seated => {}
                        Effect::Forwarded { role, op } => {
                            ctx.emit(env.roles.bound(&role)?.clone(), op, true);
                        }
                        Effect::Written { rows } => {
                            for (key, value) in rows {
                                ctx.set(key, value);
                            }
                        }
                    }
                    ctx.output(abi::encode(&Voted::Enacted));
                }
            }
            roster.write(ctx);
            Ok(())
        }

        fn carrier(ctx: &mut Execute, env: &Env, act: abi::carrier::Act) -> Result<(), Refusal> {
            let abi::carrier::Act::Valset(abi::carrier::valset::Act::Enroll {
                address,
                halo,
                invite,
            }) = act
            else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "valset takes only its own acts",
                ));
            };
            let op = Op::Enroll {
                address,
                halo,
                invite,
            };
            Self::execute(ctx, env, &abi::encode(&op))
        }

        fn carrier_access(
            _ctx: &mut Query,
            _env: &Env,
            _act: &abi::carrier::Act,
        ) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn read(ctx: &mut Query, _env: &Env, read: abi::carrier::Read) -> Result<(), Refusal> {
            use abi::carrier::valset::{Answer, Read};
            let abi::carrier::Read::Valset(read) = read else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "valset answers only its own reads",
                ));
            };
            let roster = Roster::read(ctx)?;
            let answer = match read {
                Read::Validators => Answer::Validators(
                    roster
                        .validators
                        .into_iter()
                        .map(|member| member.key)
                        .collect(),
                ),
                Read::Members => Answer::Members([roster.validators, roster.residents].concat()),
                Read::QueryPolicy => Answer::QueryPolicy(roster.queries),
                Read::HaloCleared => Answer::HaloCleared(roster.haloless),
                other => return Err(program::carrier_unasked(&other)),
            };
            ctx.respond(abi::encode(&abi::carrier::Answer::Valset(answer)));
            Ok(())
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn query(ctx: &mut Query, _env: &Env, request: &[u8]) -> Result<(), Refusal> {
            let roster = Roster::read(ctx)?;
            let reply = match abi::decode(request)? {
                Ask::Validators => Reply::Validators(
                    roster
                        .validators
                        .into_iter()
                        .map(|member| member.key)
                        .collect(),
                ),
                Ask::Members => Reply::Members([roster.validators, roster.residents].concat()),
                Ask::Settings => match ctx.get(SETTINGS) {
                    Some(voted) => Reply::Settings(abi::decode(&voted)?),
                    None => return Err(program::kernel_unasked(&Ask::Settings)),
                },
                other => return Err(program::kernel_unasked(&other)),
            };
            ctx.respond(abi::encode(&reply));
            Ok(())
        }
    }

    program::program!(Valset);
}
