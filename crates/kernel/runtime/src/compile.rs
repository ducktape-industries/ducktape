//! Compiling a module: on an engine of the compile's own, so the compiler state wasmtime pools per
//! engine goes when the compile ends, and on threads whose stack Cranelift's recursion fits in: the
//! node's named ones, or one alone. After it the system's allocator returns what it freed.
use std::io;
use std::sync::OnceLock;

use wasmtime::{Engine, Module};

const COMPILE_THREAD_STACK: usize = 64 << 20;

pub(crate) fn module(engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Module> {
    let loaded =
        image(engine, wasm).and_then(|image| unsafe { Module::deserialize(engine, image) });
    give_back();
    loaded
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn give_back() {
    unsafe { libc::malloc_trim(0) };
}

#[cfg(target_vendor = "apple")]
pub(crate) fn give_back() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

#[cfg(not(any(target_vendor = "apple", all(target_os = "linux", target_env = "gnu"))))]
pub(crate) fn give_back() {}

pub(crate) fn image(engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Vec<u8>> {
    on_compile_threads(|| {
        let compiler = Engine::new(engine.config()).expect("a fixed wasmtime configuration");
        compiler.precompile_module(wasm)
    })
}

pub(crate) fn image_on_one_thread(engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Vec<u8>> {
    let mut config = engine.config().clone();
    config.parallel_compilation(false);
    let compiler = Engine::new(&config).expect("a fixed wasmtime configuration");
    compiler.precompile_module(wasm)
}

pub(crate) fn on_one_thread<R: Send>(compile: impl FnOnce() -> R + Send) -> io::Result<R> {
    std::thread::scope(|scope| {
        let compiling = std::thread::Builder::new()
            .name("compile".to_owned())
            .stack_size(COMPILE_THREAD_STACK)
            .spawn_scoped(scope, compile)?;
        Ok(compiling
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

fn on_compile_threads<R: Send>(compile: impl FnOnce() -> R + Send) -> R {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        disk::cpus::computing(|| {
            rayon::ThreadPoolBuilder::new()
                .thread_name(|index| format!("compile-{index}"))
                .stack_size(COMPILE_THREAD_STACK)
                .build()
                .expect("the compile threads start")
        })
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

    #[test]
    fn a_compile_alone_walks_as_deep_and_makes_what_the_nodes_threads_make() {
        let walked = on_one_thread(|| walk_deeper_than(2 * DEFAULT_THREAD_STACK)).unwrap();
        assert_eq!(usize::from(walked), 2 * DEFAULT_THREAD_STACK / FRAME);
        let engine = Engine::default();
        let wasm = wat::parse_str("(module (func) (func (param i32)))").unwrap();
        let alone = image_on_one_thread(&engine, &wasm).unwrap();
        assert_eq!(alone, image(&engine, &wasm).unwrap());
    }

    #[test]
    fn a_compiled_module_belongs_to_the_engine_it_loads_into_not_to_the_one_that_compiled_it() {
        let engine = Engine::default();
        let one_empty_function = [
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
            0x03, 0x02, 0x01, 0x00, 0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b,
        ];
        let module = module(&engine, &one_empty_function).unwrap();
        assert!(Engine::same(module.engine(), &engine));
    }

    #[test]
    fn bytes_that_are_not_a_module_do_not_compile() {
        let engine = Engine::default();
        assert!(module(&engine, b"not a module").is_err());
    }
}
