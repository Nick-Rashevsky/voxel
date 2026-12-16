# Source after adding llvm-mingw/bin to PATH
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
export CXXSTDLIB_x86_64_pc_windows_gnullvm=c++
export CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_gnullvm="$PWD/packaging/windows/toolchain.cmake"
