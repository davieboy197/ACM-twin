# build-release.ps1 — build the ACM-twin v0.1.0 release binaries on Windows.
#
# The Windows counterpart of scripts/build-release.sh. It builds the
# host (Windows) binaries natively with
# `cargo build --release --features acm-ai/mistral`, writes SHA-256
# checksums with Get-FileHash, and prints a summary.
# It never fakes a binary it did not build: macOS and Linux binaries
# need their own runners (see RELEASE.md and
# .github/workflows/release.yml).
#
# Usage (PowerShell, from the repo root):
#   .\scripts\build-release.ps1

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $root

$bins = @("acm-setup", "node", "twin", "demo", "bench", "acm-node")
$built = @()
$failed = @()

Write-Host "ACM-twin release build"
Write-Host "  host: Windows ($env:PROCESSOR_ARCHITECTURE)"
Write-Host "  rustc: $(rustc --version)"
Write-Host ""

foreach ($bin in $bins) {
    Write-Host "--- building $bin"
    # --features acm-ai/mistral: the shipped app must be able to
    # run its default model (Qwen3-0.6B, in-process). Without it
    # the node starts but chat refuses every turn, even with a
    # model installed, because the binary cannot load one.
    cargo build --release --features acm-ai/mistral --bin $bin
    if ($LASTEXITCODE -eq 0) {
        $built += $bin
    } else {
        Write-Host "FAILED: $bin"
        $failed += $bin
    }
}

# Checksums for what was actually built.
$sumsPath = Join-Path $root "target\release\SHA256SUMS.txt"
"" | Out-File -FilePath $sumsPath -Encoding utf8
foreach ($bin in $built) {
    $path = Join-Path $root "target\release\$bin.exe"
    if (Test-Path $path) {
        $hash = (Get-FileHash -Algorithm SHA256 -Path $path).Hash.ToLower()
        "$hash  $bin.exe" | Out-File -FilePath $sumsPath -Append -Encoding utf8
    }
}

Write-Host ""
Write-Host "=== Release build summary ==="
Write-Host "Built here:"
if ($built.Count -eq 0) { Write-Host "  (none)" } else { $built | ForEach-Object { Write-Host "  - $_" } }
Write-Host "Not built here (needs a CI/maintainer build on that OS):"
Write-Host "  - Linux and macOS binaries (see RELEASE.md)"
if ($failed.Count -gt 0) {
    Write-Host "Failed to build on this machine:"
    $failed | ForEach-Object { Write-Host "  - $_" }
}
Write-Host "Checksums: $sumsPath"

if ($failed.Count -gt 0) { exit 1 }
exit 0
