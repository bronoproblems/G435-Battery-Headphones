$ErrorActionPreference = 'Stop'

if (-not (Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue)) {
    throw 'Cargo was not found. Install Rust and reopen PowerShell.'
}

$targetPath = Join-Path $PSScriptRoot 'target'
$releasePath = Join-Path $PSScriptRoot 'Releases'
$exeName = 'G435 Battery.exe'

Push-Location -LiteralPath $PSScriptRoot
try {
    cargo build --release --locked --target-dir $targetPath
    if ($LASTEXITCODE -ne 0) {
        throw "Release build failed (exit code $LASTEXITCODE)."
    }

    $builtExe = Join-Path $targetPath 'release/g435-battery.exe'
    $releaseExe = Join-Path $releasePath $exeName
    New-Item -Path $releasePath -ItemType Directory -Force | Out-Null
    Copy-Item -LiteralPath $builtExe -Destination $releaseExe -Force
    Write-Host "Built $releaseExe"
} finally {
    Pop-Location
}
