# Sourced with a Linux target by each release build before it compiles: names TOOLCHAIN's compilers and linker of that target, which link against glibc 2.28.
linux_compiler="${TOOLCHAIN:?the toolchain folder}/bin/${1%%-*}-linux-gnu.2.28"
linux_triple=${1//-/_}
linux_linker="CARGO_TARGET_$(printf %s "$linux_triple" | tr '[:lower:]' '[:upper:]')_LINKER"
export "CC_$linux_triple=$linux_compiler-cc" "CXX_$linux_triple=$linux_compiler-c++" "$linux_linker=$linux_compiler-cc"
