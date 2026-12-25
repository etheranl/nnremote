$ErrorActionPreference = "Stop"

$RootDir = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$DistDir = Join-Path $PSScriptRoot "dist"

Write-Host "[1/2] Running Rust workspace tests & clippy..."
cargo clippy --manifest-path (Join-Path $RootDir "Cargo.toml") --workspace --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --manifest-path (Join-Path $RootDir "Cargo.toml") --workspace
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/2] Building release NNRemote.exe & nn-cli.exe..."
cargo build --manifest-path (Join-Path $RootDir "Cargo.toml") --release -p nn-win -p nn-cli
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
Copy-Item (Join-Path $RootDir "target\release\NNRemote.exe") (Join-Path $DistDir "NNRemote.exe") -Force
Copy-Item (Join-Path $RootDir "target\release\nn-cli.exe") (Join-Path $DistDir "nn-cli.exe") -Force

Write-Host "Build complete:"
Write-Host "  GUI: $(Join-Path $DistDir 'NNRemote.exe')"
Write-Host "  CLI: $(Join-Path $DistDir 'nn-cli.exe')"
