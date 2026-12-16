#!/bin/sh
# Genera dist/queries.exe (Windows 32 bits) desde macOS.
# Requisitos: Rust (rustup) y `brew install mingw-w64`.
set -e
export PATH="$HOME/.cargo/bin:$PATH"
rustup target add i686-pc-windows-gnu
export CC_i686_pc_windows_gnu=i686-w64-mingw32-gcc
export AR_i686_pc_windows_gnu=i686-w64-mingw32-ar
cargo build --release --target i686-pc-windows-gnu
mkdir -p dist
cp target/i686-pc-windows-gnu/release/queries.exe dist/
echo "Listo: dist/queries.exe"
