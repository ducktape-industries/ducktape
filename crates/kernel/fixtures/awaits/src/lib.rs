//! An awaits program for the kernel's tests: it opens a ticket for each call a parked frame
//! waits on, and hands the frame its answer when the called program resolves it.

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::kernel::awaits::{Answer, Ask as Op, Call, FrameId, Read, Reply, Ticket, TicketRow};
    use abi::{Env, Origin, ProgramId, Refusal, Scan, reason};
    use program::{Execute, Program, Query, Reads};

    struct Awaits;

    fn ticket_key(ticket: Ticket) -> Vec<u8> {
        [b"ticket/".as_slice(), &ticket.to_be_bytes()].concat()
    }

    fn frame_prefix(frame: FrameId) -> Vec<u8> {
        [b"frame/".as_slice(), &frame.to_be_bytes()].concat()
    }

    fn frame_key(frame: FrameId, ticket: Ticket) -> Vec<u8> {
        [frame_prefix(frame), ticket.to_be_bytes().to_vec()].concat()
    }

    fn from_the_kernel(env: &Env) -> Result<(), Refusal> {
        let kernel = env.origin == Origin::System;
        match kernel {
            true => Ok(()),
            false => Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only the kernel parks a frame",
            )),
        }
    }

    fn park(
        ctx: &mut Execute,
        env: &Env,
        frame: FrameId,
        program: ProgramId,
        calls: Vec<Call>,
    ) -> Result<(), Refusal> {
        from_the_kernel(env)?;
        for call in calls {
            let row = TicketRow {
                ticket: call.ticket,
                frame,
                caller: program.clone(),
                target: call.target,
                opened: env.height,
            };
            ctx.put(ticket_key(call.ticket), &row);
            ctx.set(frame_key(frame, call.ticket), Vec::new());
        }
        let waits = !ctx.scan(Scan::prefix(frame_prefix(frame))).is_empty();
        match waits {
            true => Ok(()),
            false => Err(Refusal::new(
                reason::WRONG_STATE,
                format!("frame {frame} awaits nothing"),
            )),
        }
    }

    fn close_ticket(ctx: &mut Execute, row: &TicketRow) {
        ctx.delete(ticket_key(row.ticket));
        ctx.delete(frame_key(row.frame, row.ticket));
    }

    fn hand(ctx: &mut Execute, row: TicketRow, answer: Answer) -> Result<(), Refusal> {
        close_ticket(ctx, &row);
        ctx.resume(row.frame, row.ticket, answer)
    }

    fn resolve(
        ctx: &mut Execute,
        env: &Env,
        ticket: Ticket,
        answer: Answer,
    ) -> Result<(), Refusal> {
        let Some(row) = ctx.record::<TicketRow>(ticket_key(ticket))? else {
            return Ok(());
        };
        let by_target = env.origin == Origin::Program(row.target.clone());
        let by_the_kernel = env.origin == Origin::System;
        let answers = by_target || by_the_kernel;
        if !answers {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("only {} answers call {ticket}", row.target),
            ));
        }
        hand(ctx, row, answer)
    }

    fn close(ctx: &mut Execute, env: &Env, frame: FrameId) -> Result<(), Refusal> {
        from_the_kernel(env)?;
        let prefix = frame_prefix(frame);
        for entry in ctx.scan(Scan::prefix(&prefix)) {
            let ticket = entry.key[prefix.len()..]
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| Refusal::new(reason::PROTOCOL, "a frame index key"))?;
            ctx.delete(ticket_key(ticket));
            ctx.delete(entry.key);
        }
        Ok(())
    }

    fn followed(id: ProgramId, from: &str, to: &str) -> ProgramId {
        match id == from {
            true => to.to_owned(),
            false => id,
        }
    }

    impl Program for Awaits {
        fn renamed(ctx: &mut Execute, _env: &Env, from: &str, to: &str) -> Result<(), Refusal> {
            for entry in ctx.scan(Scan::prefix(b"ticket/")) {
                let row: TicketRow = abi::decode(&entry.value)?;
                let moved = TicketRow {
                    caller: followed(row.caller, from, to),
                    target: followed(row.target, from, to),
                    ..row
                };
                ctx.put(entry.key, &moved);
            }
            Ok(())
        }

        fn kernel(ctx: &mut Execute, env: &Env, ask: abi::kernel::Ask) -> Result<(), Refusal> {
            Self::execute(ctx, env, &ask.inner())
        }

        fn kernel_read(ctx: &mut Query, env: &Env, read: abi::kernel::Read) -> Result<(), Refusal> {
            Self::query(ctx, env, &read.inner())
        }

        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            match abi::decode(payload)? {
                Op::Park {
                    frame,
                    program,
                    calls,
                } => park(ctx, env, frame, program, calls),
                Op::Resolve { ticket, answer } => resolve(ctx, env, ticket, answer),
                Op::Close { frame } => close(ctx, env, frame),
                other => Err(program::kernel_unasked(&other)),
            }
        }

        fn access(_ctx: &mut Query, _env: &Env, _payload: &[u8]) -> Result<Vec<Need>, Refusal> {
            Ok(Vec::new())
        }

        fn resource(_ctx: &mut Query, _env: &Env, _key: &str) -> Result<Resource, Refusal> {
            Ok(Resource::default())
        }

        fn query(ctx: &mut Query, _env: &Env, request: &[u8]) -> Result<(), Refusal> {
            let read: Read = abi::decode(request)?;
            let Read::Ticket { ticket } = read else {
                return Err(program::kernel_unasked(&read));
            };
            let reply = Reply::Ticket(ctx.record(ticket_key(ticket))?);
            ctx.respond(abi::encode(&reply));
            Ok(())
        }
    }

    program::program!(Awaits);

    program::renamed!();
}
