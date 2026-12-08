$ErrorActionPreference = "Stop"

$root = $PSScriptRoot
$workspace = Split-Path $root

$version = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
if (-not $version) { throw "cannot read version from Cargo.toml" }

$mingw = Join-Path $workspace ".toolchain\mingw\w64devkit\bin"
$cargoBin = Join-Path $workspace ".toolchain\cargo\bin"
$env:RUSTUP_HOME = Join-Path $workspace ".toolchain\rustup"
$env:CARGO_HOME = Join-Path $workspace ".cargo-home"
$env:PATH = "$mingw;$cargoBin;$env:PATH"
$env:CC = "gcc"
$env:AR = "ar"
$env:DLLTOOL = "dlltool"
$env:CARGO_TARGET_DIR = Join-Path $workspace "target"

Write-Host "building version $version..."
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$built = Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-gnu\release\acctvault.exe"
if (-not (Test-Path $built)) { throw "missing build output: $built" }

$dist = Join-Path $root "dist"
if (-not (Test-Path $dist)) { New-Item -ItemType Directory -Path $dist | Out-Null }

Get-Process AcctVault -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 600

$targetExe = Join-Path $dist "AcctVault.exe"
$stagedExe = Join-Path $dist "AcctVault.new.exe"
Copy-Item $built $stagedExe -Force
if (Test-Path $targetExe) {
    try {
        Remove-Item $targetExe -Force
    } catch {
        $backup = Join-Path $dist ("AcctVault.old.exe")
        if (Test-Path $backup) { Remove-Item $backup -Force -ErrorAction SilentlyContinue }
        Move-Item $targetExe $backup -Force
    }
}
Move-Item $stagedExe $targetExe -Force
Copy-Item (Join-Path $root "README.md") (Join-Path $dist "README.md") -Force

$stage = Join-Path $workspace ".release\AcctVault-$version"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage | Out-Null
Copy-Item (Join-Path $dist "AcctVault.exe") $stage
Copy-Item (Join-Path $root "README.md") (Join-Path $stage "README.md")
$licensePath = Join-Path $root "LICENSE"
if (Test-Path $licensePath) { Copy-Item $licensePath $stage }

$zipName = "AcctVault-$version-win64.zip"
$zipPath = Join-Path $dist $zipName
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zipPath -CompressionLevel Optimal
Remove-Item $stage -Recurse -Force

$exe = Get-Item (Join-Path $dist "AcctVault.exe")
$zip = Get-Item $zipPath
$hash = (Get-FileHash $zipPath -Algorithm SHA256).Hash

$iscc = Get-Command iscc.exe -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty Source
if (-not $iscc) {
    $candidates = @(
        (Join-Path $workspace ".local-tools\InnoSetup6\ISCC.exe"),
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { $iscc = $candidate; break }
    }
}
$setupPath = $null
if ($iscc) {
    Write-Host "building installer..."
    & $iscc "/DMyAppVersion=$version" (Join-Path $root "installer\AcctVault.iss")
    if ($LASTEXITCODE -ne 0) { throw "installer build failed" }
    $setupPath = Join-Path $dist "AcctVault-$version-setup.exe"
    if (-not (Test-Path $setupPath)) { throw "missing installer output: $setupPath" }
} else {
    Write-Host "Inno Setup (ISCC.exe) not found; skipping installer"
}

Write-Host ""
Write-Host "release ready:"
Write-Host ("  version : {0}" -f $version)
Write-Host ("  exe     : {0} ({1:N0} bytes)" -f $exe.FullName, $exe.Length)
Write-Host ("  package : {0} ({1:N0} bytes)" -f $zip.FullName, $zip.Length)
Write-Host ("  sha256  : {0}" -f $hash)
if ($setupPath) {
    $setup = Get-Item $setupPath
    $setupHash = (Get-FileHash $setupPath -Algorithm SHA256).Hash
    Write-Host ("  setup   : {0} ({1:N0} bytes)" -f $setup.FullName, $setup.Length)
    Write-Host ("  setup sha256 : {0}" -f $setupHash)
}
