# Build Kiln for Windows and package it as a per-user installer.
#
#   pwsh packaging/windows/package.ps1 -Version 0.0.1
#
# Needs Inno Setup 6 (iscc) on PATH.
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'

$root = Resolve-Path "$PSScriptRoot/../.."
$arch = 'x86_64'
Set-Location $root

$env:KILN_RELEASE = '1'
cargo build --release --locked -p kiln-app
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$exe = Join-Path $root 'target/release/kiln.exe'

iscc "/DVersion=$Version" "/DArch=$arch" "/DSource=$exe" packaging/windows/kiln.iss
if ($LASTEXITCODE) { exit $LASTEXITCODE }
