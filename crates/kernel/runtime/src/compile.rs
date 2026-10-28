//! The threads wasmtime compiles a module's functions on: named, with a stack that
//! Cranelift's recursion fits in.
use std::sync::OnceLock;

const COMPILE_THREAD_STACK: usize = 64 << 20;

pub(crate) fn on_compile_threads<R: Send>(compile: impl FnOnce() -> R + Send) -> R {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|index| format!("compile-{index}"))
            .stack_size(COMPILE_THREAD_STACK)
            .build()
            .expect("the compile threads start")
    })
    .install(compile)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT_THREAD_STACK: usize = 2 << 20;
    const FRAME: usize = 64 << 10;

    fn walk_deeper_than(bytes: usize) -> u8 {
        let frame = std::hint::black_box([1u8; FRAME]);
        let is_deep_enough = bytes <= FRAME;
        if is_deep_enough {
            return frame[0];
        }
        let below = walk_deeper_than(bytes - FRAME);
        std::hint::black_box(&frame)[FRAME - 1].wrapping_add(below)
    }

    #[test]
    fn every_compile_thread_is_named_and_walks_deeper_than_the_default_stack() {
        let walked = on_compile_threads(|| {
            rayon::broadcast(|context| {
                let name = std::thread::current().name().map(str::to_owned);
                let walked = walk_deeper_than(2 * DEFAULT_THREAD_STACK);
                (context.index(), name, walked)
            })
        });
        assert!(!walked.is_empty());
        for (index, name, walked) in walked {
            assert_eq!(name, Some(format!("compile-{index}")));
            assert_eq!(usize::from(walked), 2 * DEFAULT_THREAD_STACK / FRAME);
        }
    }
}
