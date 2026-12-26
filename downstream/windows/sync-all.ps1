param(
    [switch]$Apply,
    [switch]$SkipUpstream,
    [switch]$Rebuild
)

$ErrorActionPreference = 'Continue'
$OutputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$RepoRoot = 'D:\Development\kalino'
$AppRoot = 'D:\APP\Kalino-Dev'

Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host "  Kalino 生态组件一键同步检查器 ($(if ($Apply) {'执行更新模式 -Apply'} else {'只读预览模式'}))" -ForegroundColor Cyan
Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host ""

# 1. cua-driver
Write-Host "[1/4] 检查 cua-driver..." -ForegroundColor Yellow
$cua = Get-Command 'cua-driver.exe' -ErrorAction SilentlyContinue
if (-not $cua) {
    $fallback = Join-Path $env:LOCALAPPDATA 'Programs\Cua\cua-driver\bin\cua-driver.exe'
    if (Test-Path $fallback) { $cua = Get-Item $fallback }
}
if ($cua) {
    $cuaPath = if ($cua.Source) { $cua.Source } else { $cua.FullName }
    $ver = (& $cuaPath --version 2>&1 | Out-String).Trim()
    Write-Host "  当前版本: $ver"
    if ($Apply) {
        Write-Host "  执行 cua-driver update --apply ..." -ForegroundColor Green
        & $cuaPath update --apply
    } else {
        Write-Host "  检查更新: cua-driver update (只读)" -ForegroundColor DarkGray
        & $cuaPath update 2>&1 | Select-Object -First 8 | ForEach-Object { Write-Host "    $_" }
    }
} else {
    Write-Host "  未检测到 cua-driver" -ForegroundColor DarkGray
}
Write-Host ""

# 2. ego-browser
Write-Host "[2/4] 检查 ego-browser..." -ForegroundColor Yellow
$ego = Get-Command 'ego-browser' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($ego) {
    $ver = (& $ego.Source --version 2>&1 | Out-String).Trim()
    Write-Host "  当前版本: $ver"
    if ($Apply) {
        Write-Host "  执行 ego-browser upgrade ..." -ForegroundColor Green
        & $ego.Source upgrade
    } else {
        Write-Host "  提示: 传入 -Apply 可执行 ego-browser upgrade" -ForegroundColor DarkGray
    }
} else {
    Write-Host "  未检测到 ego-browser" -ForegroundColor DarkGray
}
Write-Host ""

# 3. anode
Write-Host "[3/4] 检查 anode..." -ForegroundColor Yellow
$anode = Get-Command 'anode' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($anode) {
    $anodeVer = (& $anode.Source --version 2>&1 | Out-String).Trim()
    if (-not $anodeVer) { $anodeVer = $anode.Source }
    Write-Host "  当前版本: $anodeVer (MCP 入口: anode mcp)"
} else {
    Write-Host "  未检测到 anode" -ForegroundColor DarkGray
}
Write-Host ""

# 4. anycua/kalino upstream
Write-Host "[4/4] 检查 anycua/kalino 上游更新..." -ForegroundColor Yellow
if (-not $SkipUpstream -and (Test-Path (Join-Path $RepoRoot '.git'))) {
    Push-Location $RepoRoot
    try {
        $remotes = git remote 2>$null
        if ($remotes -contains 'upstream') {
            git fetch upstream --quiet
            $ahead = (git rev-list --count HEAD..upstream/main 2>$null)
            Write-Host "  upstream/main 领先当前分支: $ahead 个提交"
            if ([int]$ahead -gt 0) {
                git log --oneline HEAD..upstream/main -n 10 | ForEach-Object { Write-Host "    $_" -ForegroundColor Cyan }
                Write-Host "  提示: 如需合入上游提交，请在干净工作区执行 git merge upstream/main 或 rebase 后重新编译。" -ForegroundColor DarkGray
            } else {
                Write-Host "  已与 upstream/main 保持同步。" -ForegroundColor Green
            }
        } else {
            Write-Host "  未配置 upstream 远程，跳过。" -ForegroundColor DarkGray
        }
    } finally {
        Pop-Location
    }
}

if ($Rebuild) {
    Write-Host ""
    Write-Host "=== 执行本地 Release 重建并更新 D:\APP\Kalino-Dev ===" -ForegroundColor Cyan
    & (Join-Path $RepoRoot 'downstream\windows\build.ps1')
    if ($LASTEXITCODE -eq 0) {
        Copy-Item (Join-Path $RepoRoot 'client\win\target\release\kalino-agent.exe') (Join-Path $AppRoot 'kalino-agent.exe') -Force
        Copy-Item (Join-Path $RepoRoot 'crates\target\release\kalino.exe') (Join-Path $AppRoot 'kalino.exe') -Force
        Copy-Item (Join-Path $RepoRoot 'crates\voice\target\release\kalino-hear.exe') (Join-Path $AppRoot 'gpu\kalino-hear.exe') -Force
        Write-Host "已更新至 $AppRoot" -ForegroundColor Green
    }
}

Write-Host ""
Write-Host "完成！预览只读不会修改任何软件；如需自动升级组件请运行: .\sync-all.ps1 -Apply" -ForegroundColor Cyan
