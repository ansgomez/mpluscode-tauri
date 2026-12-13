# Build the mpluscode-hook helper for the host and copy it where Tauri's externalBin expects it.
# The Linux helper that runs inside WSL (resources/linux/mpluscode-hook) is built separately for
# x86_64-unknown-linux-musl (release.yml does this on Linux); see prepare-sidecar.sh -l.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$triple = (rustc -vV | Select-String '^host: (.*)$').Matches[0].Groups[1].Value
Set-Location $root
cargo build --release -p mpluscode-hook
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
New-Item -ItemType Directory -Force app/src-tauri/binaries | Out-Null
Copy-Item target/release/mpluscode-hook.exe "app/src-tauri/binaries/mpluscode-hook-$triple.exe" -Force
if (-not (Test-Path app/src-tauri/resources/linux/mpluscode-hook)) {
  Write-Warning 'resources/linux/mpluscode-hook is missing: the Windows bundle needs it (build it on Linux or in WSL with scripts/prepare-sidecar.sh -l).'
}
Write-Host "sidecar: app/src-tauri/binaries/mpluscode-hook-$triple.exe"
