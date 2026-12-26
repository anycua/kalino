$ErrorActionPreference = 'Stop'
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$VcVars = 'C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat'

if (-not (Test-Path $VcVars)) {
    throw "MSVC vcvars64.bat not found at $VcVars"
}

Write-Host "=== Building kalino-agent.exe (Windows MSVC Release) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path client\win\Cargo.toml --locked --release"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== Building kalino-hear.exe (Voice MSVC Release, DirectML + CUDA) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path crates\voice\Cargo.toml --locked --release --features directml,cuda --bin kalino-hear"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== Building kalino.exe (Core MSVC Release, DirectML-ready) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path crates\Cargo.toml --locked --release -p kalino --bin kalino --features kalino-voice/directml"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Get-Item (Join-Path $RepoRoot 'client\win\target\release\kalino-agent.exe'),
         (Join-Path $RepoRoot 'crates\voice\target\release\kalino-hear.exe'),
         (Join-Path $RepoRoot 'crates\target\release\kalino.exe') |
    Select-Object FullName, Length, LastWriteTime | Format-Table -AutoSize
