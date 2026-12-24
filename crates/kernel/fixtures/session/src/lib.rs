//! A session program for the kernel's tests: each player's position, set when it joins, moved
//! by the eight-byte deltas it sends and dropped when it leaves, and a map every player writes
//! again as long as the four bytes it sends say.
#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::session::{Call, Event};
    use abi::{Env, Refusal, reason};
    use program::{Execute, Program, Query, Reads};

    struct Walk;

    fn position_key(account: u64) -> Vec<u8> {
        format!("pos/{account}").into_bytes()
    }

    fn position(bytes: Option<Vec<u8>>) -> i64 {
        bytes
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
            .map_or(0, i64::from_le_bytes)
    }

    impl Program for Walk {
        fn execute(_ctx: &mut Execute, _env: &Env, _payload: &[u8]) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program only runs a session",
            ))
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn query(_ctx: &mut Query, _env: &Env, _request: &[u8]) -> Result<(), Refusal> {
            Ok(())
        }

        fn session(ctx: &mut Execute, _env: &Env, call: Call) -> Result<(), Refusal> {
            let key = position_key(call.input.account);
            match call.input.event {
                Event::Joined => ctx.set(key, 0i64.to_le_bytes()),
                Event::Left => ctx.delete(key),
                Event::Sent(sent) => {
                    if let Ok(length) = <[u8; 4]>::try_from(sent.body.as_slice()) {
                        ctx.set(
                            b"map".to_vec(),
                            vec![7; u32::from_le_bytes(length) as usize],
                        );
                        return Ok(());
                    }
                    let Ok(delta) = <[u8; 8]>::try_from(sent.body.as_slice()) else {
                        return Err(Refusal::new(
                            reason::INVALID_INPUT,
                            "a delta is eight bytes and a map's length four",
                        ));
                    };
                    let moved = position(ctx.get(&key)) + i64::from_le_bytes(delta);
                    ctx.set(key, moved.to_le_bytes());
                }
            }
            Ok(())
        }
    }

    program::program!(Walk);
}
