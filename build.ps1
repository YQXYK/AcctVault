$ErrorActionPreference = "Stop"

$root = $PSScriptRoot
$workspace = Split-Path $root
$mingw = Join-Path $workspace ".toolchain\mingw\w64devkit\bin"
$cargoBin = Join-Path $workspace ".toolchain\cargo\bin"

$env:RUSTUP_HOME = Join-Path $workspace ".toolchain\rustup"
$env:CARGO_HOME = Join-Path $workspace ".cargo-home"
$env:PATH = "$mingw;$cargoBin;$env:PATH"
$env:CC = "gcc"
$env:AR = "ar"
$env:DLLTOOL = "dlltool"
$env:CARGO_TARGET_DIR = Join-Path $workspace "target"

cargo build --release

$exe = Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-gnu\release\acctvault.exe"
Write-Host "built: $exe"
