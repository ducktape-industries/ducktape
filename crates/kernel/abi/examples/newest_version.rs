//! Prints the newest protocol version this source executes, for the record a release build leaves.
fn main() {
    println!("{}", abi::version::Version::NEWEST as u64);
}
