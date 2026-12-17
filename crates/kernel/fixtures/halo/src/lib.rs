// A halo program for the kernel's tests: the lane table, changed only by a message from the
// program bound to the validators role. Ids go up from 0 and are never handed out again, and a
// lane founded pinned is never paused or closed.

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::carrier::{self, halo::Listed};
    use abi::kernel::access::{Need, Resource};
    use abi::role::halo::{Class, Lane};
    use abi::{Env, Origin, Refusal, Scan, reason};
    use halo_contract::{Founded, Genesis, Op, Query as Ask, Reply};
    use program::{Execute, Program, Query, Reads};

    const LANES: &[u8] = b"l/";
    const NEXT: &[u8] = b"next";
    const NODES: &[u8] = b"n/";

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
            let voted =
                env.origin == Origin::Program(env.roles.bound(abi::role::VALIDATORS)?.clone());
            if !voted {
                return Err(Refusal::new(
                    reason::UNAUTHORIZED,
                    "only the validators' vote changes the lanes",
                ));
            }
            match abi::decode(payload)? {
                Op::Open { name, cap } => open(ctx, name, cap, env.height),
                Op::Set { name, cap, enabled } => set(ctx, name, cap, enabled),
                Op::Close { name } => close(ctx, name),
                Op::Register { .. }
                | Op::Leave
                | Op::Unplace { .. }
                | Op::Claim { .. }
                | Op::PlaceOn { .. }
                | Op::Placers { .. }
                | Op::Terms { .. }
                | Op::Migrate { .. }
                | Op::Optional { .. }
                | Op::Grants { .. }
                | Op::Allow { .. }
                | Op::Attach { .. }
                | Op::PlacersOf { .. }
                | Op::Unlist { .. } => Err(lanes_only()),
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
                Ask::Nodes { .. }
                | Ask::Node { .. }
                | Ask::Placements { .. }
                | Ask::Placement { .. }
                | Ask::NodesOf { .. }
                | Ask::Terms { .. }
                | Ask::Machine { .. }
                | Ask::Optional { .. }
                | Ask::Grants { .. }
                | Ask::Hosting { .. }
                | Ask::PlacersOf { .. }
                | Ask::GrantsOf { .. }
                | Ask::SlotsOf { .. }
                | Ask::SlotOf { .. } => return Err(lanes_only()),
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
                carrier::halo::Read::Placements { .. } | carrier::halo::Read::Slots { .. } => {
                    return Err(lanes_only());
                }
                other => return Err(program::carrier_unasked(&other)),
            };
            ctx.respond(abi::encode(&carrier::Answer::Halo(answer)));
            Ok(())
        }
    }

    program::program!(Halo);
}
