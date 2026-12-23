pub use abi;
pub use abi::{
    Blob, BlobHeader, BlobId, Cause, CryptoOp, CryptoReply, Entry, Env, HashKind, HostOp,
    HostReply, Invocation, ItemRef, Message, Origin, Outcome, ProgramCall, ProgramId, ProgramReply,
    Refusal, Root, Scan, Scheme,
    kernel::access::{Need, Resource},
    reason,
};

pub fn kernel_unasked(asked: &impl core::fmt::Debug) -> Refusal {
    Refusal::new(
        reason::UNSUPPORTED,
        format!("this program answers no kernel ask {asked:?}"),
    )
}

pub fn carrier_unasked(asked: &impl core::fmt::Debug) -> Refusal {
    Refusal::new(
        reason::UNSUPPORTED,
        format!("this program answers no carrier entry {asked:?}"),
    )
}

#[cfg(target_arch = "wasm32")]
pub use context::{Execute, Program, Query, Reads, dispatch};

#[cfg(target_arch = "wasm32")]
pub mod awaiting;

#[macro_export]
macro_rules! program {
    ($program:ty) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn alloc(len: u32) -> u32 {
            $crate::exports::alloc(len)
        }

        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn call(ptr: u32, len: u32) -> u64 {
            $crate::exports::call::<$program>(ptr, len)
        }
    };
}

#[macro_export]
macro_rules! awaiting_program {
    ($program:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub extern "C" fn alloc(len: u32) -> u32 {
                $crate::exports::alloc(len)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn call(ptr: u32, len: u32) -> u64 {
                $crate::awaiting::entry::<$program>(ptr, len)
            }
        };
    };
}

#[macro_export]
macro_rules! renamed {
    () => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub extern "C" fn renamed() {}
        };
    };
}

#[macro_export]
macro_rules! upgraded {
    () => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub extern "C" fn upgraded() {}
        };
    };
}

#[macro_export]
macro_rules! hooks {
    () => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[unsafe(no_mangle)]
            pub extern "C" fn hooks() {}
        };
    };
}

#[cfg(target_arch = "wasm32")]
pub mod exports {
    use super::{Invocation, Program, Refusal, dispatch, reason};

    pub fn alloc(len: u32) -> u32 {
        let mut buffer = Vec::<u8>::with_capacity(len as usize);
        let ptr = buffer.as_mut_ptr();
        core::mem::forget(buffer);
        ptr as u32
    }

    pub fn call<P: Program>(ptr: u32, len: u32) -> u64 {
        let request = unsafe { Vec::from_raw_parts(ptr as *mut u8, len as usize, len as usize) };
        let reply = match abi::decode::<Invocation>(&request) {
            Ok(invocation) => dispatch::<P>(invocation),
            Err(fault) => Err(Refusal::new(reason::PROTOCOL, fault.sentence)),
        };
        leak(abi::encode(&reply))
    }

    pub(crate) fn leak(bytes: Vec<u8>) -> u64 {
        let len = bytes.len() as u64;
        let ptr = bytes.as_ptr() as u64;
        core::mem::forget(bytes);
        (ptr << 32) | len
    }
}

#[cfg(target_arch = "wasm32")]
mod context {
    use borsh::{BorshDeserialize, BorshSerialize};

    use super::*;

    #[link(wasm_import_module = "ducktape")]
    unsafe extern "C" {
        fn host_call(ptr: u32, len: u32) -> u32;
        fn host_take(ptr: u32);
    }

    pub(crate) fn host(op: &HostOp) -> HostReply {
        let request = abi::encode(op);
        let len = unsafe { host_call(request.as_ptr() as u32, request.len() as u32) };
        let mut reply = vec![0u8; len as usize];
        unsafe { host_take(reply.as_mut_ptr() as u32) };
        match abi::decode(&reply) {
            Ok(reply) => reply,
            Err(fault) => panic!("{fault}"),
        }
    }

    fn protocol(expected: &str, got: HostReply) -> ! {
        panic!("host answered {got:?} where {expected} was expected")
    }

    pub trait Program {
        fn init(_ctx: &mut Execute, _env: &Env, _params: &[u8]) -> Result<(), Refusal> {
            Ok(())
        }
        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal>;
        fn access(ctx: &mut Query, env: &Env, payload: &[u8]) -> Result<Vec<Need>, Refusal>;
        fn resource(ctx: &mut Query, env: &Env, key: &str) -> Result<Resource, Refusal>;
        fn query(ctx: &mut Query, env: &Env, request: &[u8]) -> Result<(), Refusal>;
        fn session(
            _ctx: &mut Execute,
            _env: &Env,
            _call: abi::session::Call,
        ) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program runs no session",
            ))
        }
        fn hook(_ctx: &mut Execute, _env: &Env, _record: abi::hook::Record) -> Result<(), Refusal> {
            Err(Refusal::new(reason::UNSUPPORTED, "this program is no hook"))
        }
        fn hooks(
            ctx: &mut Execute,
            env: &Env,
            records: Vec<abi::hook::Record>,
        ) -> Result<(), Refusal> {
            records
                .into_iter()
                .try_for_each(|record| Self::hook(ctx, env, record))
        }
        fn renamed(_ctx: &mut Execute, _env: &Env, _from: &str, _to: &str) -> Result<(), Refusal> {
            Ok(())
        }
        fn upgraded(_ctx: &mut Execute, _env: &Env, _from: BlobId) -> Result<(), Refusal> {
            Ok(())
        }
        fn carrier(_ctx: &mut Execute, _env: &Env, _act: abi::carrier::Act) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program takes no carrier act",
            ))
        }
        fn carrier_access(
            _ctx: &mut Query,
            _env: &Env,
            _act: &abi::carrier::Act,
        ) -> Result<Vec<Need>, Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program takes no carrier act",
            ))
        }
        fn read(_ctx: &mut Query, _env: &Env, _read: abi::carrier::Read) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program answers no carrier read",
            ))
        }
        fn kernel(_ctx: &mut Execute, _env: &Env, _ask: abi::kernel::Ask) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program takes no kernel ask",
            ))
        }
        fn kernel_read(
            _ctx: &mut Query,
            _env: &Env,
            _read: abi::kernel::Read,
        ) -> Result<(), Refusal> {
            Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program answers no kernel read",
            ))
        }
    }

    pub fn dispatch<P: Program>(invocation: Invocation) -> ProgramReply {
        let Invocation { env, call } = invocation;
        match call {
            ProgramCall::Init(params) => P::init(&mut Execute(()), &env, &params),
            ProgramCall::Execute(payload) => P::execute(&mut Execute(()), &env, &payload),
            ProgramCall::Query(request) => P::query(&mut Query(()), &env, &request),
            ProgramCall::Access(payload) => access::<P>(&env, &payload),
            ProgramCall::Resource(key) => resource::<P>(&env, &key),
            ProgramCall::Hook(record) => hook::<P>(&env, record),
            ProgramCall::Hooks(records) => hooks::<P>(&env, records),
            ProgramCall::Session(call) => P::session(&mut Execute(()), &env, call),
            ProgramCall::Renamed { from, to } => P::renamed(&mut Execute(()), &env, &from, &to),
            ProgramCall::Upgraded { from } => P::upgraded(&mut Execute(()), &env, from),
            ProgramCall::Carrier(act) => P::carrier(&mut Execute(()), &env, act),
            ProgramCall::Read(read) => P::read(&mut Query(()), &env, read),
            ProgramCall::CarrierAccess(act) => carrier_access::<P>(&env, &act),
            ProgramCall::Kernel(ask) => P::kernel(&mut Execute(()), &env, ask),
            ProgramCall::KernelRead(read) => P::kernel_read(&mut Query(()), &env, read),
            ProgramCall::Resume { .. } => Err(Refusal::new(
                reason::UNSUPPORTED,
                "this program awaits nothing",
            )),
            other => Err(crate::kernel_unasked(&other)),
        }
    }

    fn access<P: Program>(env: &Env, payload: &[u8]) -> ProgramReply {
        let mut ctx = Query(());
        let needs = P::access(&mut ctx, env, payload)?;
        ctx.reply(&needs);
        Ok(())
    }

    fn carrier_access<P: Program>(env: &Env, act: &abi::carrier::Act) -> ProgramReply {
        let mut ctx = Query(());
        let needs = P::carrier_access(&mut ctx, env, act)?;
        ctx.reply(&needs);
        Ok(())
    }

    fn resource<P: Program>(env: &Env, key: &str) -> ProgramReply {
        let mut ctx = Query(());
        let resource = P::resource(&mut ctx, env, key)?;
        ctx.reply(&resource);
        Ok(())
    }

    fn hook<P: Program>(env: &Env, record: abi::hook::Record) -> ProgramReply {
        kernel(env)?;
        P::hook(&mut Execute(()), env, record)
    }

    fn hooks<P: Program>(env: &Env, records: Vec<abi::hook::Record>) -> ProgramReply {
        kernel(env)?;
        P::hooks(&mut Execute(()), env, records)
    }

    fn kernel(env: &Env) -> Result<(), Refusal> {
        let from_the_kernel = env.origin == Origin::System;
        if !from_the_kernel {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only the kernel calls a hook",
            ));
        }
        Ok(())
    }

    pub trait Reads {
        fn host(&self, op: &HostOp) -> HostReply;

        fn get(&self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
            match self.host(&HostOp::Get(key.as_ref().to_vec())) {
                HostReply::Value(value) => value,
                other => protocol("value", other),
            }
        }

        fn scan(&self, scan: Scan) -> Vec<Entry> {
            match self.host(&HostOp::Scan(scan)) {
                HostReply::Entries(entries) => entries,
                other => protocol("entries", other),
            }
        }

        fn committed_get(&self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
            match self.host(&HostOp::CommittedGet(key.as_ref().to_vec())) {
                HostReply::Value(value) => value,
                other => protocol("value", other),
            }
        }

        fn committed_scan(&self, scan: Scan) -> Vec<Entry> {
            match self.host(&HostOp::CommittedScan(scan)) {
                HostReply::Entries(entries) => entries,
                other => protocol("entries", other),
            }
        }

        fn record<T: BorshDeserialize>(&self, key: impl AsRef<[u8]>) -> Result<Option<T>, Refusal> {
            self.get(key).map(|bytes| abi::decode(&bytes)).transpose()
        }

        fn records<T: BorshDeserialize>(&self, scan: Scan) -> Result<Vec<(Vec<u8>, T)>, Refusal> {
            self.scan(scan)
                .into_iter()
                .map(|entry| Ok((entry.key, abi::decode(&entry.value)?)))
                .collect()
        }

        fn blob_get(&self, id: BlobId) -> Option<Blob> {
            match self.host(&HostOp::BlobGet(id)) {
                HostReply::Blob(blob) => blob,
                other => protocol("blob", other),
            }
        }

        fn blob_stat(&self, id: BlobId) -> Option<BlobHeader> {
            match self.host(&HostOp::BlobStat(id)) {
                HostReply::BlobHeader(header) => header,
                other => protocol("blob header", other),
            }
        }

        fn blob_read(&self, id: BlobId, offset: u64, len: u64) -> Option<Vec<u8>> {
            match self.host(&HostOp::BlobRead { id, offset, len }) {
                HostReply::Value(bytes) => bytes,
                other => protocol("value", other),
            }
        }

        fn client(&self) -> Option<String> {
            match self.host(&HostOp::Client) {
                HostReply::Client(client) => client,
                other => protocol("client", other),
            }
        }

        fn root(&self, program: impl Into<ProgramId>) -> Option<Root> {
            match self.host(&HostOp::Root(program.into())) {
                HostReply::Root(root) => root,
                other => protocol("root", other),
            }
        }

        fn query(
            &self,
            program: impl Into<ProgramId>,
            request: impl Into<Vec<u8>>,
        ) -> Result<Vec<u8>, Refusal> {
            match self.host(&HostOp::Query {
                program: program.into(),
                request: request.into(),
            }) {
                HostReply::Query(answer) => answer,
                other => protocol("query answer", other),
            }
        }

        fn resource(
            &self,
            program: impl Into<ProgramId>,
            key: impl Into<String>,
        ) -> Result<Resource, Refusal> {
            match self.host(&HostOp::Resource {
                program: program.into(),
                key: key.into(),
            }) {
                HostReply::Query(answer) => abi::decode(&answer?),
                other => protocol("query answer", other),
            }
        }

        fn ask<Q: BorshSerialize, R: BorshDeserialize>(
            &self,
            program: impl Into<ProgramId>,
            request: &Q,
        ) -> Result<R, Refusal> {
            abi::decode(&self.query(program, abi::encode(request))?)
        }

        fn sha256(&self, bytes: impl Into<Vec<u8>>) -> [u8; 32] {
            match self.host(&HostOp::Crypto(CryptoOp::Sha256(bytes.into()))) {
                HostReply::Crypto(CryptoReply::Digest(digest)) => digest,
                other => protocol("digest", other),
            }
        }

        fn verify(
            &self,
            scheme: Scheme,
            key: impl Into<Vec<u8>>,
            namespace: impl Into<Vec<u8>>,
            message: impl Into<Vec<u8>>,
            signature: impl Into<Vec<u8>>,
        ) -> Result<bool, Refusal> {
            match self.host(&HostOp::Crypto(CryptoOp::Verify {
                scheme,
                key: key.into(),
                namespace: namespace.into(),
                message: message.into(),
                signature: signature.into(),
            })) {
                HostReply::Crypto(CryptoReply::Verified(valid)) => Ok(valid),
                HostReply::Refused(refusal) => Err(refusal),
                other => protocol("verdict", other),
            }
        }
    }

    pub struct Execute(());

    impl Execute {
        pub(crate) fn new() -> Execute {
            Execute(())
        }
    }

    impl Query {
        pub(crate) fn new() -> Query {
            Query(())
        }
    }

    impl Reads for Execute {
        fn host(&self, op: &HostOp) -> HostReply {
            host(op)
        }
    }

    impl Execute {
        pub fn set(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) {
            match host(&HostOp::Set {
                key: key.into(),
                value: value.into(),
            }) {
                HostReply::Done => {}
                other => protocol("done", other),
            }
        }

        pub fn delete(&mut self, key: impl Into<Vec<u8>>) {
            match host(&HostOp::Delete(key.into())) {
                HostReply::Done => {}
                other => protocol("done", other),
            }
        }

        pub fn put<T: BorshSerialize>(&mut self, key: impl Into<Vec<u8>>, record: &T) {
            self.set(key, abi::encode(record))
        }

        pub fn blob_put(
            &mut self,
            hash: HashKind,
            kind: impl Into<String>,
            body: impl Into<Vec<u8>>,
        ) -> Result<BlobId, Refusal> {
            match host(&HostOp::put(hash, kind.into(), body.into(), None)) {
                HostReply::BlobId(id) => Ok(id),
                HostReply::Refused(refusal) => Err(refusal),
                other => protocol("blob id", other),
            }
        }

        /// Has `target` run `payload` in this frame once this handler
        /// returns; with `reply`, its outcome comes back as a
        /// `Cause::Completion`.
        pub fn emit(
            &mut self,
            target: impl Into<ProgramId>,
            payload: impl Into<Vec<u8>>,
            reply: bool,
        ) -> ItemRef {
            self.send(Message {
                target: target.into(),
                payload: payload.into(),
                reply,
                acting: None,
            })
        }

        pub fn emit_as(
            &mut self,
            account: abi::AccountNumber,
            target: impl Into<ProgramId>,
            payload: impl Into<Vec<u8>>,
            reply: bool,
        ) -> ItemRef {
            self.send(Message {
                target: target.into(),
                payload: payload.into(),
                reply,
                acting: Some(account),
            })
        }

        pub fn send(&mut self, message: Message) -> ItemRef {
            match host(&HostOp::Emit(message)) {
                HostReply::Item(item) => item,
                other => protocol("item", other),
            }
        }

        pub fn event(&mut self, payload: impl Into<Vec<u8>>) {
            match host(&HostOp::Event(payload.into())) {
                HostReply::Done => {}
                other => protocol("done", other),
            }
        }

        pub fn output(&mut self, bytes: impl Into<Vec<u8>>) {
            match host(&HostOp::Output(bytes.into())) {
                HostReply::Done => {}
                other => protocol("done", other),
            }
        }

        pub fn defer(&mut self) -> Result<abi::kernel::awaits::Ticket, Refusal> {
            match host(&HostOp::Defer) {
                HostReply::Ticket(ticket) => Ok(ticket),
                HostReply::Refused(refusal) => Err(refusal),
                other => protocol("ticket", other),
            }
        }

        pub fn resume(
            &mut self,
            frame: abi::kernel::awaits::FrameId,
            ticket: abi::kernel::awaits::Ticket,
            answer: abi::kernel::awaits::Answer,
        ) -> Result<(), Refusal> {
            match host(&HostOp::Resume {
                frame,
                ticket,
                answer,
            }) {
                HostReply::Done => Ok(()),
                HostReply::Refused(refusal) => Err(refusal),
                other => protocol("done", other),
            }
        }

        pub fn resolve(
            &mut self,
            env: &Env,
            ticket: abi::kernel::awaits::Ticket,
            answer: abi::kernel::awaits::Answer,
        ) -> Result<(), Refusal> {
            let awaits = env.roles.bound(abi::role::AWAITS)?.clone();
            let op = abi::kernel::awaits::Ask::Resolve { ticket, answer };
            self.emit(awaits, abi::encode(&op), false);
            Ok(())
        }
    }

    pub struct Query(());

    impl Reads for Query {
        fn host(&self, op: &HostOp) -> HostReply {
            host(op)
        }
    }

    impl Query {
        pub fn respond(&mut self, bytes: impl Into<Vec<u8>>) {
            match host(&HostOp::Respond(bytes.into())) {
                HostReply::Done => {}
                other => protocol("done", other),
            }
        }

        pub fn reply<R: BorshSerialize>(&mut self, reply: &R) {
            self.respond(abi::encode(reply))
        }
    }
}
