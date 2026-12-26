param(
    [ValidateSet('auto', 'xasr-stream', 'xasr-offline', 'qwen3-torch', 'custom-api')]
    [string]$Mode = 'auto',
    [string]$Hotwords = 'Edge,T3,Cursor,VS Code,GitHub,PR,Chrome,PowerShell,SkyVox,MCP',
    [switch]$AllowDownload,
    [string]$Repo = 'zjc1772665101-source/SkyVox'
)

$ErrorActionPreference = 'SilentlyContinue'
$root = $PSScriptRoot
$env:Path = "$root\gpu;$root;$env:Path"
if (Test-Path "$root\gpu\onnxruntime.dll") {
    $env:ORT_DYLIB_PATH = "$root\gpu\onnxruntime.dll"
} elseif (Test-Path "$root\onnxruntime.dll") {
    $env:ORT_DYLIB_PATH = "$root\onnxruntime.dll"
}
$env:SKYVOX_VOICE_METRICS = '1'
Set-Location $root

# Read persisted settings from %LOCALAPPDATA%\SkyVox\settings.json (fallback to legacy Kalino)
$settingsPath = Join-Path $env:LOCALAPPDATA 'SkyVox\settings.json'
if (-not (Test-Path $settingsPath)) {
    $legacySettings = Join-Path $env:LOCALAPPDATA 'Kalino\settings.json'
    if (Test-Path $legacySettings) { $settingsPath = $legacySettings }
}
$settings = $null
if (Test-Path $settingsPath) {
    try { $settings = Get-Content -Raw -Encoding UTF8 $settingsPath | ConvertFrom-Json } catch {}
}

if ($Mode -eq 'auto') {
    $saved = if ($settings -and $settings.asr_backend) { [string]$settings.asr_backend } else { 'xasr-offline' }
    if ($saved -in @('xasr-stream', 'xasr-offline', 'qwen3-torch', 'custom-api')) {
        $Mode = $saved
    } else {
        $Mode = 'xasr-offline'
    }
}

$logDir = Join-Path $env:LOCALAPPDATA 'SkyVox'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "skyvox-$Mode.log"

$runtimeDirs = @($root)
if ($env:SKYVOX_RUNTIME_DIR) { $runtimeDirs += $env:SKYVOX_RUNTIME_DIR }
function Resolve-ModelDir([string]$sub) {
    foreach ($dir in $runtimeDirs) {
        $base = Join-Path $dir "models\$sub"
        if (Test-Path -LiteralPath (Join-Path $base 'tokens.txt') -PathType Leaf) { return $base }
    }
    return $null
}

function Get-HfHubDir {
    if ($env:HF_HUB_CACHE) { return $env:HF_HUB_CACHE }
    if ($env:HUGGINGFACE_HUB_CACHE) { return $env:HUGGINGFACE_HUB_CACHE }
    if ($env:HF_HOME) { return (Join-Path $env:HF_HOME 'hub') }
    $cache = if ($env:XDG_CACHE_HOME) { $env:XDG_CACHE_HOME } else { Join-Path $env:USERPROFILE '.cache' }
    return (Join-Path $cache 'huggingface\hub')
}

function Test-Qwen3OnnxCached {
    $snap = Join-Path (Get-HfHubDir) 'models--csukuangfj2--sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25\snapshots\68818b2313fe77bd06f6a7c5068ff3ef59d02b8a'
    foreach ($f in @('conv_frontend.onnx', 'encoder.int8.onnx', 'decoder.int8.onnx')) {
        if (-not (Test-Path (Join-Path $snap $f))) { return $false }
    }
    return $true
}

function Resolve-RuntimeFile([string]$relative) {
    foreach ($dir in $runtimeDirs) {
        $file = Join-Path $dir $relative
        if (Test-Path -LiteralPath $file -PathType Leaf) { return (Get-Item -LiteralPath $file).FullName }
    }
}
$py = Resolve-RuntimeFile 'qwen3-torch-venv\Scripts\python.exe'
$srv = Resolve-RuntimeFile 'qwen3_torch_stt_server.py'
$modelConfig = Resolve-RuntimeFile 'models\Qwen3-ASR-0.6B\config.json'
$qwenPort = 18900
if ($env:SKYVOX_QWEN_PORT -and [int]::TryParse($env:SKYVOX_QWEN_PORT, [ref]$qwenPort)) {
    if ($qwenPort -lt 1 -or $qwenPort -gt 65535) { $qwenPort = 18900 }
} else { $qwenPort = 18900 }
$env:SKYVOX_QWEN_PORT = "$qwenPort"
$env:SKYVOX_QWEN_DIRECTML = $null
$env:SKYVOX_QWEN_INSTANCE = $null
$qwenUrl = "http://127.0.0.1:$qwenPort"

function Download-ReleaseModel([string]$assetName, [string]$targetSubDir) {
    $ErrorActionPreference = 'Stop'
    $headers = @{ 'User-Agent' = 'SkyVox-ModelDownloader/1.0'; 'Accept' = 'application/vnd.github+json' }
    $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers -TimeoutSec 15
    $zipAsset = $rel.assets | Where-Object { $_.name -eq $assetName } | Select-Object -First 1
    $sumAsset = $rel.assets | Where-Object { $_.name -match 'SHA256SUMS' } | Select-Object -First 1
    if (-not $zipAsset -or -not $sumAsset) {
        throw "Release $($rel.tag_name) missing $assetName or SHA256SUMS"
    }
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("skyvox-model-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    try {
        $zipPath = Join-Path $tmp $assetName
        $sumPath = Join-Path $tmp $sumAsset.name
        "[$(Get-Date -Format s)] Downloading $assetName from $($rel.tag_name)..." | Out-File -FilePath $logFile -Append
        Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zipPath -Headers $headers -TimeoutSec 600
        Invoke-WebRequest -Uri $sumAsset.browser_download_url -OutFile $sumPath -Headers $headers -TimeoutSec 30

        $expected = $null
        foreach ($line in (Get-Content -Path $sumPath)) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -eq $assetName) {
                    $expected = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $expected) { throw "SHA-256 entry for $assetName not found in $($sumAsset.name)" }
        $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "SHA-256 mismatch for $assetName (expected $expected, got $actual)"
        }

        $dest = Join-Path $root "models\$targetSubDir"
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        Expand-Archive -Path $zipPath -DestinationPath $dest -Force
        "[$(Get-Date -Format s)] Installed $assetName -> $dest (SHA-256 verified)" | Out-File -FilePath $logFile -Append
        return $dest
    } finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Prompt-InitialOfflineDownload {
    try {
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
        $res = [System.Windows.Forms.MessageBox]::Show(
            "SkyVox did not find a local X-ASR Offline model (~125 MB, 0 VRAM, 71 ms high-accuracy).`r`n`r`nDownload it now from GitHub Releases (SHA-256 verified)?`r`nClick No to cancel without downloading anything.",
            "SkyVox — Download Speech Model",
            [System.Windows.Forms.MessageBoxButtons]::YesNo,
            [System.Windows.Forms.MessageBoxIcon]::Question
        )
        return ($res -eq [System.Windows.Forms.DialogResult]::Yes)
    } catch {
        return $false
    }
}

# Pre-flight model readiness check BEFORE stopping the running SkyVox instance.
# Never silently download optional models unless the user explicitly clicked to download (-AllowDownload).
$resolvedModelDir = $null
$qwenUseTorch = $false
switch ($Mode) {
    'xasr-offline' {
        $resolvedModelDir = Resolve-ModelDir 'zipformer-offline'
        if (-not $resolvedModelDir) {
            if ($AllowDownload -or (Prompt-InitialOfflineDownload)) {
                try {
                    $resolvedModelDir = Download-ReleaseModel 'SkyVox-Model-X-ASR-Offline.zip' 'zipformer-offline'
                } catch {
                    "[$(Get-Date -Format s)] Failed to download X-ASR Offline model: $($_.Exception.Message)" | Out-File -FilePath $logFile -Append
                    exit 1
                }
            } else {
                $fallback = Resolve-ModelDir 'zipformer-480ms'
                if ($fallback) {
                    "[$(Get-Date -Format s)] X-ASR Offline not downloaded; falling back to installed X-ASR Streaming." | Out-File -FilePath $logFile -Append
                    $Mode = 'xasr-stream'
                    $resolvedModelDir = $fallback
                } else {
                    "[$(Get-Date -Format s)] X-ASR Offline model missing and download declined; exiting without background download." | Out-File -FilePath $logFile -Append
                    exit 0
                }
            }
        }
    }
    'xasr-stream' {
        $resolvedModelDir = Resolve-ModelDir 'zipformer-480ms'
        if (-not $resolvedModelDir) {
            if ($AllowDownload) {
                try {
                    $resolvedModelDir = Download-ReleaseModel 'SkyVox-Model-X-ASR-Stream.zip' 'zipformer-480ms'
                } catch {
                    "[$(Get-Date -Format s)] Failed to download X-ASR Streaming model: $($_.Exception.Message)" | Out-File -FilePath $logFile -Append
                    exit 1
                }
            } else {
                # Never silently download on startup; fall back safely to bundled xasr-offline if installed.
                $fallback = Resolve-ModelDir 'zipformer-offline'
                if ($fallback) {
                    "[$(Get-Date -Format s)] X-ASR Streaming not downloaded; falling back to bundled X-ASR Offline without downloading." | Out-File -FilePath $logFile -Append
                    $Mode = 'xasr-offline'
                    $resolvedModelDir = $fallback
                } else {
                    "[$(Get-Date -Format s)] X-ASR Streaming not downloaded and -AllowDownload not set; refusing silent download." | Out-File -FilePath $logFile -Append
                    exit 0
                }
            }
        }
    }
    'qwen3-torch' {
        if ($py -and $srv -and $modelConfig) {
            $qwenUseTorch = $true
        } elseif ((Test-Qwen3OnnxCached) -or $AllowDownload) {
            $qwenUseTorch = $false
        } else {
            $fallback = Resolve-ModelDir 'zipformer-offline'
            if (-not $fallback) { $fallback = Resolve-ModelDir 'zipformer-480ms' }
            if ($fallback) {
                "[$(Get-Date -Format s)] Qwen3 GPU model not downloaded; falling back to bundled X-ASR without downloading." | Out-File -FilePath $logFile -Append
                $Mode = if ($fallback -like '*zipformer-offline*') { 'xasr-offline' } else { 'xasr-stream' }
                $resolvedModelDir = $fallback
            } else {
                "[$(Get-Date -Format s)] Qwen3 GPU model not downloaded and -AllowDownload not set; refusing silent download." | Out-File -FilePath $logFile -Append
                exit 0
            }
        }
    }
}

# Scope shutdown to this installation. A second portable copy can have the same file names.
$ownedServers = @(Get-CimInstance Win32_Process -Filter "Name='python.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $srv -and $_.CommandLine -and $_.CommandLine.IndexOf($srv, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
if ($qwenUseTorch) {
    $listeners = Get-NetTCPConnection -LocalPort $qwenPort -State Listen -ErrorAction SilentlyContinue |
        Where-Object { $_.LocalAddress -in @('0.0.0.0', '127.0.0.1', '::') }
    foreach ($listener in $listeners) {
        if ($listener.OwningProcess -notin $ownedServers.ProcessId) {
            "[SkyVox] Qwen3 port $qwenPort is already in use" | Out-File -FilePath $logFile -Append
            exit 1
        }
    }
}
Get-Process -Name 'skyvox', 'skyvox-agent', 'skyvox-hear', 'kalino', 'kalino-agent', 'kalino-hear' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and (Split-Path -Parent $_.Path) -eq $root } |
    Stop-Process -Force -ErrorAction SilentlyContinue
foreach ($server in $ownedServers) {
    Stop-Process -Id $server.ProcessId -Force -ErrorAction SilentlyContinue
}

Start-Sleep -Milliseconds 450

if (Test-Path "$root\Ensure-CuaDriver.ps1") {
    & "$root\Ensure-CuaDriver.ps1"
}

$exe = if (Test-Path "$root\skyvox.exe") { "$root\skyvox.exe" } else { "$root\kalino.exe" }
$qwenProc = $null

try {
    switch ($Mode) {
        'xasr-stream' {
            & $exe start --voice-model-dir $resolvedModelDir --hotwords $Hotwords *>> $logFile
        }
        'xasr-offline' {
            & $exe start --voice-model-dir $resolvedModelDir --hotwords $Hotwords *>> $logFile
        }
        'qwen3-torch' {
            if ($qwenUseTorch) {
                $idlePolicy = switch (([string]$settings.qwen_idle_policy).Trim().ToLowerInvariant()) {
                    { $_ -in @('keep','vram','resident') } { 'keep' }
                    { $_ -in @('unload','evict','full') } { 'unload' }
                    default { 'ram' }
                }
                $idleMins = 5
                if (-not [int]::TryParse([string]$settings.qwen_idle_mins, [ref]$idleMins) -or $idleMins -lt 1 -or $idleMins -gt 120) { $idleMins = 5 }
                $srvLog = Join-Path $logDir 'skyvox-qwen3-torch-server.log'
                $modelDir = Split-Path -Parent $modelConfig
                $instance = [Guid]::NewGuid().ToString('N')
                $env:SKYVOX_QWEN_INSTANCE = $instance
                $serverArgs = @(('"' + $srv + '"'), '--port', "$qwenPort", '--use-context', '--model-dir', ('"' + $modelDir + '"'), '--idle-policy', $idlePolicy, '--idle-mins', "$idleMins")
                $qwenProc = Start-Process -FilePath $py -ArgumentList $serverArgs -WindowStyle Hidden -PassThru -RedirectStandardOutput $srvLog -RedirectStandardError ($srvLog + '.err') -ErrorAction Stop
                $ready = $false
                $timer = [Diagnostics.Stopwatch]::StartNew()
                while ($timer.Elapsed.TotalSeconds -lt 95 -and -not $qwenProc.HasExited) {
                    Start-Sleep -Milliseconds 300
                    try {
                        $r = Invoke-RestMethod -Uri "$qwenUrl/health" -TimeoutSec 2 -MaximumRedirection 0 -UseBasicParsing -ErrorAction Stop
                        if ($r.ok -eq $true -and $r.instance -ceq $instance -and $r.state -eq 'gpu' -and -not $qwenProc.HasExited) {
                            $ready = $true
                            break
                        }
                    } catch {}
                }
                if (-not $ready) {
                    "[SkyVox] Qwen3 startup failed or timed out. See $srvLog.err" | Out-File -FilePath $logFile -Append
                    exit 1
                }
                if ($qwenPort -eq 18900) {
                    & $exe start --voice-preset qwen3-torch --hotwords $Hotwords *>> $logFile
                } else {
                    & $exe start --stt-url "$qwenUrl/v1" --stt-model 'Qwen/Qwen3-ASR-0.6B' --hotwords $Hotwords *>> $logFile
                }
            } else {
                # DirectML has no Python supervisor or live idle controls.
                $env:SKYVOX_QWEN_DIRECTML = '1'
                & $exe start --voice-preset qwen3-0.6b --voice-device directml --hotwords $Hotwords *>> $logFile
            }
        }
        'custom-api' {
            $url = if ($settings -and $settings.custom_stt_url) { ([string]$settings.custom_stt_url).Trim() } else { '' }
            $model = if ($settings -and $settings.custom_stt_model) { ([string]$settings.custom_stt_model).Trim() } else { '' }
            $key = if ($settings -and $settings.custom_stt_key) { ([string]$settings.custom_stt_key).Trim() } else { '' }
            if ([string]::IsNullOrWhiteSpace($url)) {
                $dir = Resolve-ModelDir 'zipformer-offline'
                if (-not $dir) { $dir = Resolve-ModelDir 'zipformer-480ms' }
                if ($dir) {
                    "[SkyVox] custom-api selected without custom_stt_url; falling back to bundled X-ASR" | Out-File -FilePath $logFile -Append
                    & $exe start --voice-model-dir $dir --hotwords $Hotwords *>> $logFile
                } else {
                    "[SkyVox] custom-api selected without custom_stt_url and no local model installed" | Out-File -FilePath $logFile -Append
                    exit 0
                }
            } else {
                $argsList = @('start', '--stt-url', $url, '--hotwords', $Hotwords)
                if (-not [string]::IsNullOrWhiteSpace($model)) {
                    $argsList += @('--stt-model', $model)
                }
                if (-not [string]::IsNullOrWhiteSpace($key)) {
                    $env:SKYVOX_CUSTOM_STT_KEY = $key
                    $argsList += @('--stt-key-env', 'SKYVOX_CUSTOM_STT_KEY')
                }
                & $exe @argsList *>> $logFile
            }
        }
    }
} finally {
    Remove-Item Env:\SKYVOX_CUSTOM_STT_KEY -ErrorAction SilentlyContinue
    if ($qwenProc) {
        try {
            if (-not $qwenProc.HasExited) {
                if ($PSVersionTable.PSVersion.Major -ge 7) { $qwenProc.Kill($true) }
                else {
                    Get-CimInstance Win32_Process -Filter "ParentProcessId=$($qwenProc.Id) AND Name='python.exe'" |
                        Where-Object { $_.CommandLine -and $_.CommandLine.Contains($srv) } |
                        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
                    $qwenProc.Kill()
                }
                [void]$qwenProc.WaitForExit(3000)
            }
        } finally { $qwenProc.Dispose() }
    }
}
