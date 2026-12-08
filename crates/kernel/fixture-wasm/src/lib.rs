//! The kernel fixture programs as wasm32 bytes, compiled from crates/kernel/fixtures and packed
//! with the interface each declares by this crate's build script whenever a test suite that loads
//! them builds.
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
    CROSSPOND => "fixture_crosspond",
    FOUNDED_HALO => "fixture_founded_halo",
    FOUNDED_IDENTITY => "fixture_founded_identity",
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
