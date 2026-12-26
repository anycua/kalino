param(
    [switch]$VerboseLog
)

$ErrorActionPreference = 'SilentlyContinue'

$logDir = Join-Path $env:LOCALAPPDATA 'kalino'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir 'cua-driver.log'

function Find-CuaDriver {
    $cmd = Get-Command 'cua-driver.exe' -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source) { return $cmd.Source }
    $fallback = Join-Path $env:LOCALAPPDATA 'Programs\Cua\cua-driver\bin\cua-driver.exe'
    if (Test-Path $fallback) { return $fallback }
    return $null
}

function Test-CuaDaemonRunning([string]$ExePath) {
    try {
        $out = & $ExePath status 2>&1 | Out-String
        return ($LASTEXITCODE -eq 0 -and $out -notmatch 'not running')
    } catch {
        return $false
    }
}

$cuaExe = Find-CuaDriver
if (-not $cuaExe) {
    if ($VerboseLog) { Write-Host "[cua-driver] 未检测到本机安装，跳过自动拉起" -ForegroundColor DarkGray }
    return
}

if (Test-CuaDaemonRunning $cuaExe) {
    if ($VerboseLog) { Write-Host "[cua-driver] 后台服务已在运行，直接复用" -ForegroundColor Green }
    return
}

try {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $cuaExe
    $psi.Arguments = 'serve --no-overlay'
    $psi.WorkingDirectory = Split-Path -Parent $cuaExe
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    $proc = [System.Diagnostics.Process]::Start($psi)

    $deadline = (Get-Date).AddMilliseconds(2500)
    $ready = $false
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 150
        if (Test-CuaDaemonRunning $cuaExe) {
            $ready = $true
            break
        }
        if ($proc -and $proc.HasExited) { break }
    }

    $ts = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'
    if ($ready) {
        "[$ts] Started cua-driver serve --no-overlay (pid=$($proc.Id))" | Out-File -FilePath $logFile -Append -Encoding utf8
        if ($VerboseLog) { Write-Host "[cua-driver] 已自动在后台静默启动 (PID: $($proc.Id))" -ForegroundColor Green }
    } else {
        "[$ts] Attempted cua-driver serve --no-overlay, readiness check timed out" | Out-File -FilePath $logFile -Append -Encoding utf8
        if ($VerboseLog) { Write-Host "[cua-driver] 后台启动中（稍后自动可用）" -ForegroundColor Yellow }
    }
} catch {
    $ts = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'
    "[$ts] Failed to start cua-driver: $_" | Out-File -FilePath $logFile -Append -Encoding utf8
    if ($VerboseLog) { Write-Host "[cua-driver] 启动失败: $_" -ForegroundColor Yellow }
}
