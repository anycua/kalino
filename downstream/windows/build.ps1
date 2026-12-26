$ErrorActionPreference = 'Stop'
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$VcVars = 'C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat'

if (-not (Test-Path $VcVars)) {
    throw "MSVC vcvars64.bat not found at $VcVars"
}

Write-Host "=== Building skyvox-agent.exe (Windows MSVC Release) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path client\win\Cargo.toml --locked --release"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== Building skyvox-hear.exe (Voice MSVC Release, DirectML + CUDA) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path crates\voice\Cargo.toml --locked --release --features directml,cuda --bin skyvox-hear"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "=== Building skyvox.exe (Core MSVC Release, DirectML-ready) ===" -ForegroundColor Cyan
cmd /c "call `"$VcVars`" >nul && cd /d `"$RepoRoot`" && cargo build --manifest-path crates\Cargo.toml --locked --release -p kalino --bin skyvox --features kalino-voice/directml"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Get-Item (Join-Path $RepoRoot 'client\win\target\release\skyvox-agent.exe'),
         (Join-Path $RepoRoot 'crates\voice\target\release\skyvox-hear.exe'),
         (Join-Path $RepoRoot 'crates\target\release\skyvox.exe') |
    Select-Object FullName, Length, LastWriteTime | Format-Table -AutoSize
