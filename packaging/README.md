# Build Voxel Desktop

Use a clean Linux x86-64 checkout with rustup (the toolchain is pinned),
GCC/G++, make, CMake 3.x, Python ≥3.11, zstd and NSIS 3 with Unicode support.
On Ubuntu install build-essential, cmake, pkg-config, python3, zstd and nsis.
Use the exact LLVM-MinGW UCRT archive and SHA-256 from
[the manual workflow](../.github/workflows/release.yml). Extract it to a
dedicated directory and export LLVM_MINGW pointing at its absolute path.

```bash
cargo check --locked --all-targets --features jpeg-ls
cargo test --locked --release --features jpeg-ls -- --test-threads=1
cargo build --locked --release --features jpeg-ls --bin voxel-dicom
rustup target add x86_64-pc-windows-gnullvm
export PATH="$PATH:$LLVM_MINGW/bin"
source packaging/windows/cross.sh
cargo build --locked --release --features jpeg-ls --bin voxel-dicom --target x86_64-pc-windows-gnullvm
python3 tools/release.py
(cd dist && sha256sum -c SHA256SUMS.txt)
```

To refresh notices, run cargo tree --locked --features jpeg-ls for both
targets (use --target), then set CARGO_HOME to your registry root,
RUST_NOTICES to $(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html
and LLVM_NOTICES to $LLVM_MINGW/LICENSE.TXT and run python3 tools/third_party.py
on Debian with the common license texts installed. Review the diff before building.
Check [release instructions](../docs/RELEASE.md) before distribution.

## 1.1.1 stable packaging
Use the stable profile, GNU recipes in FULL-SOURCE and one Universal payload for all Linux packages. See [release instructions](../docs/RELEASE.md).

## Historical 1.1.0 release candidate
The RC launchers under packaging/rc redirect desktop settings and cache to RC-profile next to the executable. Extract into a writable test directory. Running the binary directly uses the normal stable profile. For Arch, export VOXEL_UNIVERSAL_SHA256 from the verified frozen Universal archive before using makepkg. Never substitute a candidate archive. [Unsigned macOS test instructions](../docs/MACOS_UNSIGNED_RU.md).
