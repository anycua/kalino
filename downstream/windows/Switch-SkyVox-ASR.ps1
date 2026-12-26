param(
    [ValidateSet('auto', 'xasr-stream', 'xasr-offline', 'qwen3-torch', 'custom-api')]
    [string]$Mode = 'auto',
    [string]$Hotwords = 'Edge,T3,Cursor,VS Code,GitHub,PR,Chrome,PowerShell,SkyVox,MCP'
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
    $saved = if ($settings -and $settings.asr_backend) { [string]$settings.asr_backend } else { 'xasr-stream' }
    if ($saved -in @('xasr-stream', 'xasr-offline', 'qwen3-torch', 'custom-api')) {
        $Mode = $saved
    } else {
        $Mode = 'xasr-stream'
    }
}

$logDir = Join-Path $env:LOCALAPPDATA 'SkyVox'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "skyvox-$Mode.log"

# Stop existing SkyVox / legacy processes cleanly
Get-Process -Name 'skyvox', 'skyvox-agent', 'skyvox-hear', 'kalino', 'kalino-agent', 'kalino-hear' -ErrorAction SilentlyContinue |
    Stop-Process -Force -ErrorAction SilentlyContinue

# Stop any local PyTorch Qwen3 STT server to release 100% VRAM
Get-CimInstance Win32_Process -Filter "Name='python.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -like '*qwen3_torch_stt_server.py*' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }

Start-Sleep -Milliseconds 450

if (Test-Path "$root\Ensure-CuaDriver.ps1") {
    & "$root\Ensure-CuaDriver.ps1"
}

$exe = if (Test-Path "$root\skyvox.exe") { "$root\skyvox.exe" } else { "$root\kalino.exe" }
$qwenProc = $null

function Resolve-ModelDir([string]$sub) {
    foreach ($base in @("$root\models\$sub", "D:\APP\Kalino-Dev\models\$sub")) {
        if (Test-Path $base) { return $base }
    }
    return $null
}

try {
    switch ($Mode) {
        'xasr-stream' {
            $dir = Resolve-ModelDir 'zipformer-480ms'
            if ($dir) {
                & $exe start --voice-model-dir $dir --hotwords $Hotwords *>> $logFile
            } else {
                & $exe start --hotwords $Hotwords *>> $logFile
            }
        }
        'xasr-offline' {
            $dir = Resolve-ModelDir 'zipformer-offline'
            if ($dir) {
                & $exe start --voice-model-dir $dir --hotwords $Hotwords *>> $logFile
            } else {
                & $exe start --hotwords $Hotwords *>> $logFile
            }
        }
        'qwen3-torch' {
            $py = if (Test-Path "$root\qwen3-torch-venv\Scripts\python.exe") {
                "$root\qwen3-torch-venv\Scripts\python.exe"
            } else {
                'D:\APP\Kalino-Dev\qwen3-torch-venv\Scripts\python.exe'
            }
            $srv = if (Test-Path "$root\qwen3_torch_stt_server.py") {
                "$root\qwen3_torch_stt_server.py"
            } else {
                'D:\APP\Kalino-Dev\qwen3_torch_stt_server.py'
            }
            $srvLog = Join-Path $logDir 'skyvox-qwen3-torch-server.log'
            $qwenProc = Start-Process -FilePath $py -ArgumentList @($srv, '--port', '18900', '--use-context') -WindowStyle Hidden -PassThru -RedirectStandardOutput $srvLog -RedirectStandardError ($srvLog + '.err')
            $ready = $false
            for ($i = 0; $i -lt 120; $i++) {
                Start-Sleep -Milliseconds 500
                if ($qwenProc.HasExited) { break }
                try {
                    $r = Invoke-WebRequest -Uri 'http://127.0.0.1:18900/health' -TimeoutSec 2 -UseBasicParsing
                    if ($r.StatusCode -eq 200) { $ready = $true; break }
                } catch {}
            }
            if (-not $ready) {
                "[SkyVox] qwen3-torch server failed to become healthy within 60s" | Out-File -FilePath $logFile -Append
                exit 1
            }
            & $exe start --voice-preset qwen3-torch --hotwords $Hotwords *>> $logFile
        }
        'custom-api' {
            $url = if ($settings -and $settings.custom_stt_url) { ([string]$settings.custom_stt_url).Trim() } else { '' }
            $model = if ($settings -and $settings.custom_stt_model) { ([string]$settings.custom_stt_model).Trim() } else { '' }
            $key = if ($settings -and $settings.custom_stt_key) { ([string]$settings.custom_stt_key).Trim() } else { '' }
            if ([string]::IsNullOrWhiteSpace($url)) {
                "[SkyVox] custom-api selected without custom_stt_url; falling back to xasr-stream" | Out-File -FilePath $logFile -Append
                $dir = Resolve-ModelDir 'zipformer-480ms'
                if ($dir) {
                    & $exe start --voice-model-dir $dir --hotwords $Hotwords *>> $logFile
                } else {
                    & $exe start --hotwords $Hotwords *>> $logFile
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
    if ($qwenProc -and -not $qwenProc.HasExited) {
        Stop-Process -Id $qwenProc.Id -Force -ErrorAction SilentlyContinue
    }
}
