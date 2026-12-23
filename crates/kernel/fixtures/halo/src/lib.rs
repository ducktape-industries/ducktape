//! A halo program for the kernel's tests: the lane table, changed only by a message from the
//! program bound to the validators role, and the nodes that register themselves, each with the slot
//! its owner places on it. Lane ids go up from 0 and are never handed out again, and a lane founded
//! pinned is never paused or closed.
use abi::role::halo::{Class, Lane};
use borsh::{BorshDeserialize, BorshSerialize};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Founded {
    pub name: String,
    pub cap: Class,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Genesis {
    pub lanes: Vec<Founded>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Op {
    Open {
        name: String,
        cap: Class,
    },
    Set {
        name: String,
        cap: Class,
        enabled: bool,
    },
    Close {
        name: String,
    },
    Register {
        owner: u64,
    },
    Claim {
        node: Vec<u8>,
    },
    PlaceOn {
        node: Vec<u8>,
        program: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Query {
    Lanes,
    Lane { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Reply {
    Lanes(Vec<Lane>),
    Lane(Option<Lane>),
}

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::carrier::{self, halo::Listed};
    use abi::kernel::access::{Need, Resource};
    use abi::role::halo::{Class, Grants, Lane, Slot};
    use abi::{AccountNumber, Env, Origin, Principal, Refusal, Scan, reason};
    use program::{Execute, Program, Query, Reads};

    use crate::{Founded, Genesis, Op, Query as Ask, Reply};

    const LANES: &[u8] = b"l/";
    const NEXT: &[u8] = b"next";
    const NODES: &[u8] = b"n/";
    const SLOTS: &[u8] = b"s/";

    struct Halo;

    fn lanes_only() -> Refusal {
        Refusal::new(
            reason::INVALID_INPUT,
            "the kernel's halo fixture keeps lanes only",
        )
    }

    fn node_key(key: &[u8]) -> Vec<u8> {
        [NODES, key].concat()
    }

    fn register(ctx: &mut Execute, env: &Env, owner: u64) -> Result<(), Refusal> {
        let Origin::External(key) = &env.origin else {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "a node registers itself",
            ));
        };
        let asks_for_another = env
            .sender
            .as_ref()
            .is_some_and(|sender| *sender != abi::Principal::Account(owner));
        if asks_for_another {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "a key that holds an account asks only for that account",
            ));
        }
        let listed = Listed {
            owner: None,
            asks: Some(owner),
        };
        ctx.put(node_key(key), &listed);
        Ok(())
    }

    fn account(env: &Env) -> Result<AccountNumber, Refusal> {
        match env.sender {
            Some(Principal::Account(account)) => Ok(account),
            _ => Err(Refusal::new(
                reason::UNAUTHORIZED,
                "the key holds no account",
            )),
        }
    }

    fn listed_node(ctx: &impl Reads, node: &[u8]) -> Result<Listed, Refusal> {
        ctx.record(node_key(node))?
            .ok_or_else(|| Refusal::new(reason::NOT_FOUND, "no such node"))
    }

    fn claim(ctx: &mut Execute, env: &Env, node: &[u8]) -> Result<(), Refusal> {
        let account = account(env)?;
        if listed_node(ctx, node)?.asks != Some(account) {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "the node asks another account to claim it",
            ));
        }
        let claimed = Listed {
            owner: Some(account),
            asks: None,
        };
        ctx.put(node_key(node), &claimed);
        Ok(())
    }

    fn place(
        ctx: &mut Execute,
        env: &Env,
        node: Vec<u8>,
        program: String,
    ) -> Result<(), Refusal> {
        let by = account(env)?;
        if listed_node(ctx, &node)?.owner != Some(by) {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only a node's owner places on it",
            ));
        }
        let slot = Slot {
            id: 0,
            node,
            program,
            folder: None,
            by,
            since: env.height,
        };
        ctx.put([SLOTS, &slot.node].concat(), &slot);
        Ok(())
    }

    fn slots(ctx: &impl Reads, node: &[u8]) -> Result<Vec<carrier::halo::Granted>, Refusal> {
        let slot: Option<Slot> = ctx.record([SLOTS, node].concat())?;
        let granted = slot.map(|slot| carrier::halo::Granted {
            slot,
            grants: Grants::default(),
        });
        Ok(granted.into_iter().collect())
    }

    fn lane_key(name: &str) -> Vec<u8> {
        [LANES, name.as_bytes()].concat()
    }

    fn lane(ctx: &impl Reads, name: &str) -> Result<Option<Lane>, Refusal> {
        ctx.record(lane_key(name))
    }

    fn listed(ctx: &impl Reads, name: &str) -> Result<Lane, Refusal> {
        lane(ctx, name)?.ok_or_else(|| Refusal::new(reason::NOT_FOUND, "no such lane"))
    }

    fn pinned() -> Refusal {
        Refusal::new(
            reason::INVALID_INPUT,
            "a pinned lane is never paused or closed",
        )
    }

    /// The validators' `Open`: a lane a vote lists is never pinned.
    fn open(ctx: &mut Execute, name: String, cap: Class, since: u64) -> Result<(), Refusal> {
        let opened = Founded {
            name,
            cap,
            pinned: false,
        };
        list(ctx, opened, since)
    }

    fn list(ctx: &mut Execute, founded: Founded, since: u64) -> Result<(), Refusal> {
        let Founded { name, cap, pinned } = founded;
        if lane(ctx, &name)?.is_some() {
            return Err(Refusal::new(reason::ALREADY_EXISTS, "the lane is listed"));
        }
        let next: u16 = ctx.record(NEXT)?.unwrap_or(0);
        let Ok(id) = u8::try_from(next) else {
            return Err(Refusal::new(
                reason::CAPACITY,
                "every lane id was handed out",
            ));
        };
        let lane = Lane {
            name,
            id,
            cap,
            enabled: true,
            pinned,
            since,
        };
        ctx.put(lane_key(&lane.name), &lane);
        ctx.put(NEXT, &(next + 1));
        Ok(())
    }

    fn set(ctx: &mut Execute, name: String, cap: Class, enabled: bool) -> Result<(), Refusal> {
        let listed = listed(ctx, &name)?;
        let pauses_a_pinned_lane = listed.pinned && !enabled;
        if pauses_a_pinned_lane {
            return Err(pinned());
        }
        let set = Lane {
            cap,
            enabled,
            ..listed
        };
        ctx.put(lane_key(&name), &set);
        Ok(())
    }

    fn close(ctx: &mut Execute, name: String) -> Result<(), Refusal> {
        if listed(ctx, &name)?.pinned {
            return Err(pinned());
        }
        ctx.delete(lane_key(&name));
        Ok(())
    }

    fn lanes(ctx: &Query) -> Result<Vec<Lane>, Refusal> {
        let mut lanes: Vec<Lane> = ctx
            .records(Scan::prefix(LANES))?
            .into_iter()
            .map(|(_, lane)| lane)
            .collect();
        lanes.sort_by_key(|lane| lane.id);
        Ok(lanes)
    }

    impl Program for Halo {
        fn init(ctx: &mut Execute, _env: &Env, params: &[u8]) -> Result<(), Refusal> {
            let genesis: Genesis = abi::decode(params)?;
            for founded in genesis.lanes {
                list(ctx, founded, 0)?;
            }
            Ok(())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            let op = match abi::decode(payload)? {
                Op::Claim { node } => return claim(ctx, env, &node),
                Op::PlaceOn { node, program } => return place(ctx, env, node, program),
                op => op,
            };
            let voted =
                env.origin == Origin::Program(env.roles.bound(abi::role::VALIDATORS)?.clone());
            if !voted {
                return Err(Refusal::new(
                    reason::UNAUTHORIZED,
                    "only the validators' vote changes the lanes",
                ));
            }
            match op {
                Op::Open { name, cap } => open(ctx, name, cap, env.height),
                Op::Set { name, cap, enabled } => set(ctx, name, cap, enabled),
                Op::Close { name } => close(ctx, name),
                Op::Register { .. } | Op::Claim { .. } | Op::PlaceOn { .. } => Err(lanes_only()),
            }
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn query(ctx: &mut Query, _env: &Env, request: &[u8]) -> Result<(), Refusal> {
            let reply = match abi::decode(request)? {
                Ask::Lanes => Reply::Lanes(lanes(ctx)?),
                Ask::Lane { name } => Reply::Lane(lane(ctx, &name)?),
            };
            ctx.respond(abi::encode(&reply));
            Ok(())
        }

        fn carrier(ctx: &mut Execute, env: &Env, act: carrier::Act) -> Result<(), Refusal> {
            let carrier::Act::Halo(carrier::halo::Act::Register { owner }) = act else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "halo takes only its own acts",
                ));
            };
            register(ctx, env, owner)
        }

        fn read(ctx: &mut Query, _env: &Env, read: carrier::Read) -> Result<(), Refusal> {
            let carrier::Read::Halo(read) = read else {
                return Err(Refusal::new(
                    reason::UNSUPPORTED,
                    "halo answers only its own reads",
                ));
            };
            let answer = match read {
                carrier::halo::Read::Lanes => carrier::halo::Answer::Lanes(lanes(ctx)?),
                carrier::halo::Read::Node { key } => {
                    carrier::halo::Answer::Node(ctx.record(node_key(&key))?)
                }
                carrier::halo::Read::Placements { .. } => return Err(lanes_only()),
                carrier::halo::Read::Slots { node, .. } => carrier::halo::Answer::Slots {
                    slots: slots(ctx, &node)?,
                    next: None,
                },
                other => return Err(program::carrier_unasked(&other)),
            };
            ctx.respond(abi::encode(&carrier::Answer::Halo(answer)));
            Ok(())
        }
    }

    program::program!(Halo);
}
