//! The perf map: with `DUCKTAPE_PERF_MAP=1` each compiled function is written to
//! `/tmp/perf-<pid>.map` as `<code>::<function index>`, so perf names a program's frames.
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock, PoisonError};

use wasmtime::Module;

static MAP: OnceLock<Option<Mutex<File>>> = OnceLock::new();

pub(crate) fn note(module: &Module, name: &str) {
    let Some(map) = MAP.get_or_init(open) else {
        return;
    };
    let lines = lines(module, name);
    let _ = map
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .write_all(lines.as_bytes());
}

fn open() -> Option<Mutex<File>> {
    if std::env::var_os("DUCKTAPE_PERF_MAP").is_none_or(|value| value != "1") {
        return None;
    }
    let path = format!("/tmp/perf-{}.map", std::process::id());
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
        .map(Mutex::new)
}

fn lines(module: &Module, name: &str) -> String {
    let base = module.text().as_ptr() as usize;
    module
        .functions()
        .map(|function| {
            format!(
                "{:x} {:x} {name}::{}\n",
                base + function.offset,
                function.len,
                function.index.as_u32()
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use wasmtime::Engine;

    use super::*;

    #[test]
    fn each_defined_function_is_named_by_its_code_and_index_inside_the_module_text() {
        let wasm = wat::parse_str(
            r#"(module
                (import "env" "f" (func))
                (func (export "a") call 0)
                (func (export "b") (result i32) i32.const 7))"#,
        )
        .unwrap();
        let module = Module::new(&Engine::default(), wasm).unwrap();
        let text = module.text().as_ptr_range();
        let text = (text.start as usize)..(text.end as usize);
        let lines = lines(&module, "c0de");
        let named: Vec<(usize, usize, &str)> = lines
            .lines()
            .map(|line| {
                let mut fields = line.split(' ');
                let start = usize::from_str_radix(fields.next().unwrap(), 16).unwrap();
                let len = usize::from_str_radix(fields.next().unwrap(), 16).unwrap();
                (start, len, fields.next().unwrap())
            })
            .collect();
        assert_eq!(
            named.iter().map(|(_, _, name)| *name).collect::<Vec<_>>(),
            ["c0de::1", "c0de::2"]
        );
        for (start, len, _) in named {
            assert!(len > 0 && text.contains(&start) && start + len <= text.end);
        }
    }
}
