// A blobs program for the kernel's tests, on the blobs contract: an account puts a bundle, a
// current validator's key receipts it, a quorum of receipts marks it held, its putter's Taken
// unindexes each blob a program holds, and its Release every blob of a kind over a range.

#[cfg(target_arch = "wasm32")]
mod program {
    use abi::kernel::access::{Need, Resource};
    use abi::kernel::validators;
    use abi::role;
    use abi::{Env, HostOp, HostReply, Origin, Principal, Refusal, Scan, reason};
    use blob::contract::storage::{STOWING, Stowing};
    use blob::contract::{
        Bundle, Custody, Entry, Holding, NEXT, Op, Query as Ask, Reply, bundle_key, index_key,
        index_prefix, indexed_bundle, quorum,
    };
    use program::{Execute, Program, Query, Reads};

    struct Blobs;

    fn bundle(ctx: &impl Reads, n: u64) -> Result<Option<Bundle>, Refusal> {
        ctx.record(bundle_key(n))
    }

    fn put(ctx: &mut Execute, env: &Env, blobs: Vec<Entry>) -> Result<(), Refusal> {
        let Some(Principal::Account(putter)) = env.sender else {
            return Err(Refusal::new(reason::UNAUTHORIZED, "an account puts blobs"));
        };
        if blobs.is_empty() {
            return Err(Refusal::new(reason::INVALID_INPUT, "a put names a blob"));
        }
        let n: u64 = ctx.record(NEXT)?.unwrap_or(0);
        for entry in &blobs {
            ctx.set(index_key(&entry.id, n), Vec::new());
        }
        let bundle = Bundle {
            putter,
            height: env.height,
            blobs,
            custody: Custody::Receipted(Vec::new()),
        };
        ctx.put(bundle_key(n), &bundle);
        ctx.put(NEXT, &(n + 1));
        ctx.output(abi::encode(&n));
        Ok(())
    }

    fn receipt(ctx: &mut Execute, env: &Env, n: u64) -> Result<(), Refusal> {
        let Origin::External(key) = &env.origin else {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "a validator's key receipts",
            ));
        };
        let validators::Reply::Validators(seated) = ctx.ask(
            env.roles.bound(role::VALIDATORS)?.clone(),
            &validators::Read::Validators,
        )?
        else {
            return Err(Refusal::new(reason::UNEXPECTED_REPLY, "validators"));
        };
        if !seated.contains(key) {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "not a current validator",
            ));
        }
        let Some(mut bundle) = bundle(ctx, n)? else {
            return Err(Refusal::new(reason::NOT_FOUND, "no such bundle"));
        };
        let Custody::Receipted(mut keys) = bundle.custody else {
            return Err(Refusal::new(reason::WRONG_STATE, "the bundle is held"));
        };
        if keys.contains(key) {
            return Err(Refusal::new(reason::DUPLICATE, "already receipted"));
        }
        keys.push(key.clone());
        let counted = keys.iter().filter(|key| seated.contains(key)).count();
        bundle.custody = if counted >= quorum(seated.len()) {
            Custody::Held { since: env.height }
        } else {
            Custody::Receipted(keys)
        };
        ctx.put(bundle_key(n), &bundle);
        Ok(())
    }

    fn taken(ctx: &mut Execute, env: &Env, blobs: Vec<abi::BlobId>) -> Result<(), Refusal> {
        let Some(Principal::Account(sender)) = env.sender else {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "an account ends its own bundles' custody",
            ));
        };
        let mut taken: u64 = 0;
        for blob in blobs {
            let mut custody = Vec::new();
            for entry in ctx.scan(Scan::prefix(index_prefix(&blob))) {
                let Some(n) = indexed_bundle(&entry.key, &blob) else {
                    continue;
                };
                let Some(put) = bundle(ctx, n)? else {
                    continue;
                };
                let put_by_the_sender = put.putter == sender;
                if put_by_the_sender {
                    custody.push(entry.key);
                }
            }
            if custody.is_empty() {
                continue;
            }
            for key in &custody {
                ctx.delete(key.clone());
            }
            let readable_without_its_bundles = matches!(
                ctx.host(&HostOp::BlobStat(blob)),
                HostReply::BlobHeader(Some(_))
            );
            if readable_without_its_bundles {
                for key in &custody {
                    if let Some(n) = indexed_bundle(key, &blob) {
                        unname(ctx, n, |entry| entry.id == blob)?;
                    }
                }
                taken += 1;
                continue;
            }
            for key in custody {
                ctx.set(key, Vec::new());
            }
        }
        ctx.output(abi::encode(&taken));
        Ok(())
    }

    fn release(
        ctx: &mut Execute,
        env: &Env,
        from: u64,
        to: u64,
        kind: String,
    ) -> Result<(), Refusal> {
        let Some(Principal::Account(sender)) = env.sender else {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "an account ends its own bundles' custody",
            ));
        };
        let mut released: u64 = 0;
        for n in from..to {
            let Some(put) = bundle(ctx, n)? else {
                continue;
            };
            if put.putter != sender {
                continue;
            }
            for entry in put.blobs.iter().filter(|entry| entry.kind == kind) {
                let key = index_key(&entry.id, n);
                if ctx.get(&key).is_some() {
                    ctx.delete(key);
                    released += 1;
                }
            }
            unname(ctx, n, |entry| entry.kind == kind)?;
        }
        ctx.output(abi::encode(&released));
        Ok(())
    }

    fn indexed(ctx: &mut Execute) -> Result<(), Refusal> {
        ctx.output(abi::encode(&true));
        Ok(())
    }

    fn unname(ctx: &mut Execute, n: u64, ended: impl Fn(&Entry) -> bool) -> Result<(), Refusal> {
        let Some(mut put) = bundle(ctx, n)? else {
            return Ok(());
        };
        let named = put.blobs.len();
        put.blobs.retain(|entry| !ended(entry));
        if put.blobs.len() == named {
            return Ok(());
        }
        if put.blobs.is_empty() {
            ctx.delete(bundle_key(n));
        } else {
            ctx.put(bundle_key(n), &put);
        }
        Ok(())
    }

    fn held(ctx: &Query, blob: abi::BlobId) -> Result<Option<Holding>, Refusal> {
        for entry in ctx.scan(Scan::prefix(index_prefix(&blob))) {
            let Some(n) = indexed_bundle(&entry.key, &blob) else {
                continue;
            };
            let Some(bundle) = bundle(ctx, n)? else {
                continue;
            };
            let Custody::Held { since } = bundle.custody else {
                continue;
            };
            let Some(named) = bundle.blobs.into_iter().find(|entry| entry.id == blob) else {
                continue;
            };
            return Ok(Some(Holding {
                bundle: n,
                len: named.len,
                kind: named.kind,
                since,
            }));
        }
        Ok(None)
    }

    fn unsupported() -> Refusal {
        Refusal::new(reason::UNSUPPORTED, "this fixture lists no storages")
    }

    impl Program for Blobs {
        fn execute(ctx: &mut Execute, env: &Env, payload: &[u8]) -> Result<(), Refusal> {
            match abi::decode(payload)? {
                Op::Put { blobs } => put(ctx, env, blobs),
                Op::Receipt { bundle } => receipt(ctx, env, bundle),
                Op::Taken { blobs } => taken(ctx, env, blobs),
                Op::Release { from, to, kind } => release(ctx, env, from, to, kind),
                Op::Index { .. } => indexed(ctx),
                Op::List { .. } => {
                    let first = Stowing::Past {
                        after: None,
                        kinds: 0,
                    };
                    ctx.put(STOWING, &first);
                    Ok(())
                }
                Op::Unlist { .. }
                | Op::Copies { .. }
                | Op::Stow { .. }
                | Op::Stand { .. }
                | Op::Offer { .. } => Err(unsupported()),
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
                Ask::Held { blob } => Reply::Held(held(ctx, blob)?),
                Ask::Bundle { n } => Reply::Bundle(bundle(ctx, n)?),
                Ask::Storages | Ask::Stowed { .. } | Ask::Offers | Ask::Stowage | Ask::Readers => {
                    return Err(unsupported());
                }
            };
            ctx.respond(abi::encode(&reply));
            Ok(())
        }
    }

    program::program!(Blobs);
}
