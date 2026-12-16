@echo off
REM Compila Queries para Windows de 32 bits (necesario con un cliente Oracle de 32 bits).
REM Requisitos: Rust (https://rustup.rs) y "Build Tools for Visual Studio" con C++.

rustup target add i686-pc-windows-msvc
cargo build --release --target i686-pc-windows-msvc
if errorlevel 1 exit /b 1

echo.
echo Ejecutable: target\i686-pc-windows-msvc\release\queries.exe
