param(
    [switch]$CheckOnly,
    [switch]$Apply,
    [string]$CurrentVersion = '1.0.0',
    [string]$Repo = 'zjc1772665101-source/SkyVox'
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$logDir = Join-Path $env:LOCALAPPDATA 'SkyVox'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir 'skyvox-updater.log'

function Parse-SemVer([string]$raw) {
    $clean = ($raw -replace '^[vV]', '').Split('-')[0].Trim()
    $parts = $clean.Split('.')
    while ($parts.Count -lt 3) { $parts += '0' }
    return [Version]::new([int]$parts[0], [int]$parts[1], [int]$parts[2])
}

try {
    $headers = @{ 'User-Agent' = "SkyVox/$CurrentVersion"; 'Accept' = 'application/vnd.github+json' }
    $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers -TimeoutSec 6
    $latestTag = [string]$rel.tag_name
    $hasUpdate = $false
    if (-not [string]::IsNullOrWhiteSpace($latestTag)) {
        $hasUpdate = (Parse-SemVer $latestTag) -gt (Parse-SemVer $CurrentVersion)
    }

    if ($CheckOnly -or -not $Apply) {
        @{
            has_update = $hasUpdate
            current    = $CurrentVersion
            latest     = $latestTag
            url        = [string]$rel.html_url
        } | ConvertTo-Json -Compress
        exit 0
    }

    if (-not $hasUpdate) {
        "[$(Get-Date -Format s)] Already up to date ($CurrentVersion vs $latestTag)" | Out-File -FilePath $logFile -Append
        exit 0
    }

    $zipAsset = $rel.assets | Where-Object { $_.name -match 'windows-x64\.zip$' } | Select-Object -First 1
    $sumAsset = $rel.assets | Where-Object { $_.name -match 'SHA256SUMS' } | Select-Object -First 1
    if (-not $zipAsset -or -not $sumAsset) {
        throw "Release $latestTag missing windows-x64.zip or SHA256SUMS asset"
    }

    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("skyvox-update-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    try {
        $zipPath = Join-Path $tmp $zipAsset.name
        $sumPath = Join-Path $tmp $sumAsset.name
        Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zipPath -Headers $headers -TimeoutSec 120
        Invoke-WebRequest -Uri $sumAsset.browser_download_url -OutFile $sumPath -Headers $headers -TimeoutSec 30

        $expected = $null
        foreach ($line in (Get-Content -Path $sumPath)) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -eq $zipAsset.name) {
                    $expected = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $expected) { throw "SHA-256 entry for $($zipAsset.name) not found in $($sumAsset.name)" }
        $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "SHA-256 mismatch: expected $expected, got $actual"
        }

        $stage = Join-Path $tmp 'stage'
        Expand-Archive -Path $zipPath -DestinationPath $stage -Force

        # Stop running SkyVox binaries before replacing executables
        Get-Process -Name 'skyvox', 'skyvox-agent', 'skyvox-hear', 'kalino', 'kalino-agent', 'kalino-hear' -ErrorAction SilentlyContinue |
            Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 700

        # Overlay updated binaries & scripts while preserving user models/venvs
        Get-ChildItem -Path $stage -Force | ForEach-Object {
            $dest = Join-Path $root $_.Name
            if ($_.PSIsContainer) {
                if (-not (Test-Path $dest)) { New-Item -ItemType Directory -Path $dest -Force | Out-Null }
                Copy-Item -Path (Join-Path $_.FullName '*') -Destination $dest -Recurse -Force
            } else {
                Copy-Item -Path $_.FullName -Destination $dest -Force
            }
        }

        "[$(Get-Date -Format s)] Updated SkyVox $CurrentVersion -> $latestTag (SHA-256 verified)" | Out-File -FilePath $logFile -Append

        # Relaunch using saved backend preference
        $switcher = Join-Path $root 'Switch-SkyVox-ASR.ps1'
        if (Test-Path $switcher) {
            Start-Process -FilePath 'pwsh.exe' -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-WindowStyle', 'Hidden', '-File', $switcher, '-Mode', 'auto') -WindowStyle Hidden
        }
    } finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
} catch {
    "[$(Get-Date -Format s)] Update error: $($_.Exception.Message)" | Out-File -FilePath $logFile -Append
    if ($CheckOnly) {
        @{ has_update = $false; current = $CurrentVersion; latest = ''; error = $_.Exception.Message } | ConvertTo-Json -Compress
        exit 1
    }
    throw
}
