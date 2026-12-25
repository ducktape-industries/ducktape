//! The kernel fixture programs as wasm32 bytes, compiled from crates/kernel/fixtures and packed
//! with the interface each declares by this crate's build script whenever a test suite that loads
//! them builds, the folder a test opens a node of them in, and the code no compiler finishes.
mod home;

pub use home::{Home, home};

macro_rules! fixtures {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(pub const $name: &[u8] = include_bytes!(concat!(env!("FIXTURE_WASM"), "/", $file, ".wasm"));)*
        pub const ALL: &[(&str, &[u8])] = &[$(($file, $name)),*];
    };
}

fixtures! {
    ACCESS => "fixture_access",
    AWAITER => "fixture_awaiter",
    AWAITS => "fixture_awaits",
    BLOBS => "fixture_blobs",
    HALO => "fixture_halo",
    IDENTITY => "fixture_identity",
    ORACLE => "fixture_oracle",
    OWNERSHIP => "fixture_ownership",
    PROBE => "fixture_probe",
    PROBE_BATCH => "fixture_probe_batch",
    PROGRAMS => "fixture_programs",
    RELAY => "fixture_relay",
    SCHEDULER => "fixture_scheduler",
    SESSION => "fixture_session",
    VALSET => "fixture_valset",
}

/// 1,000 nested loops over 2,000 locals: 31 KB the compiler was still on after two hours.
pub fn endless() -> Vec<u8> {
    let (depth, locals) = (1000, 2000);
    let adds = |n: usize| {
        let (one, other) = (1 + n, 1 + (n * 7 + 1) % locals);
        format!("(local.set {one} (i64.add (local.get {one}) (local.get {other})))")
    };
    let text = format!(
        "(module (func (param i32) (local {}) {} {} {}))",
        "i64 ".repeat(locals),
        "(loop (br_if 0 (local.get 0)) ".repeat(depth),
        (0..locals).map(adds).collect::<String>(),
        "(br_if 0 (local.get 0)))".repeat(depth),
    );
    wat::parse_str(text).unwrap()
}
