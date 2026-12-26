#!/usr/bin/env bash
# From the repository root with POSIX MinGW-w64 and Rust 1.96 on PATH.
# ../staticwin/libstdc++.a is from the POSIX cross-compiler.
# ../linuxlink/libc.so points to the Debian 12 x86_64 libc.so.6.
set -eu
export CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_STRIP=symbols
test -f ../staticwin/libstdc++.a
test -f ../linuxlink/libc.so
cargo rustc --offline --locked --release --features jpeg-ls --target x86_64-pc-windows-gnu --bin voxel-dicom -- -L native="$(cd .. && pwd)"/staticwin -C link-arg=-static-libgcc
cargo rustc --offline --locked --release --features jpeg-ls --target x86_64-unknown-linux-gnu --bin voxel-dicom -- -L native="$(cd .. && pwd)"/linuxlink
python3 tools/beta111.py windows linux
