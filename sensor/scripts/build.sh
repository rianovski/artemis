#!/bin/sh
# Static linux/amd64 binaries in target/x86_64-unknown-linux-musl/release.
# Pure-Rust crates link with rust-lld; crates with C code need cargo-zigbuild
# (brew install zig && cargo install cargo-zigbuild).
set -e
cd "$(dirname "$0")/.."
if command -v cargo-zigbuild >/dev/null 2>&1; then
  cargo zigbuild --release --target x86_64-unknown-linux-musl "$@"
else
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --target x86_64-unknown-linux-musl "$@"
fi
