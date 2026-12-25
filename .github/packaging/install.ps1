# Kalino on Windows in one line, its compiled programs, with no administrator:
#     powershell -ExecutionPolicy ByPass -c "irm <this file's raw address> | iex"
# It finds the newest Windows package in the release's SHA256SUMS, downloads it, checks it against its SHA-256, unpacks
# it into %LOCALAPPDATA%\Kalino\<version>\ and puts that folder on the user's PATH in place of an earlier version's. Run
# it again to update, or to mend an install that lost a file; the old version stays until removed. To remove Kalino:
# take its folder off the user's PATH and delete %LOCALAPPDATA%\Kalino\<version>\.
#   KALINO_FROM   where the release is: a URL or a folder with SHA256SUMS and the packages (GitHub's latest release by
#                 default)
# It all runs in a block of its own, and nothing calls exit: run by iex in the user's own PowerShell, it leaves that
# PowerShell's preferences and functions as they were, and an exit would close it. Plain ASCII: Windows PowerShell 5.1
# reads a file with no byte order mark in the system's code page.

& {

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'      # Invoke-WebRequest's progress bar makes a download many times slower
$Record = 'installed.txt'                     # in an install's folder: its package's SHA-256, then the files it put

function Get-ReleaseFile([string]$From, [string]$Name, [string]$Work) {
    $out = Join-Path $Work $Name
    if ($From -match '^https?://') {
        Invoke-WebRequest -UseBasicParsing -Uri "$From/$Name" -OutFile $out
    } else {
        Copy-Item -LiteralPath (Join-Path $From $Name) -Destination $out
    }
    $out
}

# The newest package for the platform in a release's SHA256SUMS: its SHA-256, its name and its version. The lines go by
# their names, where 0.10.0 comes before 0.9.0, so they are put in the order of their versions.
function Find-Package([string]$Sums, [string]$Platform) {
    $pattern = "^([0-9a-f]{64})  (kalino-([0-9]+(\.[0-9]+)+)-$Platform\.zip)$"
    $found = foreach ($line in Get-Content -LiteralPath $Sums) {
        if ($line -match $pattern) {
            [pscustomobject]@{ Sha = $Matches[1]; Name = $Matches[2]; Version = $Matches[3]; Order = [version]$Matches[3] }
        }
    }
    $found | Sort-Object Order | Select-Object -Last 1
}

# Whether the folder holds all that the package with this SHA-256 put there: what it wrote down there, every file of it.
function Test-Whole([string]$Folder, [string]$Sha) {
    $written = Join-Path $Folder $Record
    if (-not (Test-Path -LiteralPath $written -PathType Leaf)) { return $false }
    $lines = @(Get-Content -LiteralPath $written)
    if ($lines.Count -lt 2 -or $lines[0] -ne $Sha) { return $false }
    foreach ($file in $lines[1..($lines.Count - 1)]) {
        if (-not (Test-Path -LiteralPath (Join-Path $Folder $file) -PathType Leaf)) { return $false }
    }
    $true
}

# The package unpacked beside the folder it goes to, on the same drive, then put in its place by a rename: a run cut
# short leaves no folder half made, and the system's temporary folder may be on another drive, where Windows PowerShell
# moves no folder. An install there before, one that lost a file, is moved aside first and removed after.
function Install-Folder([string]$Zip, [string]$Folder, [string]$Sha) {
    $parent = Split-Path -Parent $Folder
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
    $unpacked = Join-Path $parent ((Split-Path -Leaf $Folder) + '.unpacking-' + [guid]::NewGuid())
    $aside = Join-Path $parent ((Split-Path -Leaf $Folder) + '.replaced-' + [guid]::NewGuid())
    try {
        Expand-Archive -LiteralPath $Zip -DestinationPath $unpacked
        $root = (Get-Item -LiteralPath $unpacked).FullName
        $files = @(Get-ChildItem -LiteralPath $root -Recurse -File -Force | ForEach-Object { $_.FullName.Substring($root.Length + 1) })
        Set-Content -LiteralPath (Join-Path $root $Record) -Value (@($Sha) + $files) -Encoding Ascii
        if (Test-Path -LiteralPath $Folder) {
            try {
                Move-Item -LiteralPath $Folder -Destination $aside
            } catch {
                throw "$Folder is in use: close Kalino, then run this again."
            }
        }
        try {
            Move-Item -LiteralPath $unpacked -Destination $Folder
        } catch {
            if (Test-Path -LiteralPath $aside) { Move-Item -LiteralPath $aside -Destination $Folder }     # as it was
            throw
        }
    } finally {
        foreach ($left in @($unpacked, $aside)) {
            if (Test-Path -LiteralPath $left) { Remove-Item -LiteralPath $left -Recurse -Force -ErrorAction SilentlyContinue }
        }
    }
}

# The user's PATH (the registry's, its %VARIABLES% kept as written) with this folder first and none of an earlier
# version's; running programs are told the environment changed.
function Set-UserPath([string]$Folder, [string]$Versions) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')       # opened to write, made if missing
    $old = $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $kept = @($old -split ';' | Where-Object { $_ -and -not $_.StartsWith("$Versions\", 'OrdinalIgnoreCase') })
    $key.SetValue('Path', ((@($Folder) + $kept) -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
    $key.Close()
    [Environment]::SetEnvironmentVariable('KALINO_INSTALLED', '1', 'User')     # setting one broadcasts the change
    [Environment]::SetEnvironmentVariable('KALINO_INSTALLED', $null, 'User')
}

function Install-Kalino {
    $from = if ($env:KALINO_FROM) { $env:KALINO_FROM } else { 'https://github.com/anycua/kalino/releases/latest/download' }
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    if ($arch -notin @('AMD64', 'ARM64')) { throw "Kalino's Windows programs are built for x86_64; this computer is $arch." }
    $platform = 'windows-x86_64'
    $protocols = [Net.ServicePointManager]::SecurityProtocol
    $work = Join-Path ([IO.Path]::GetTempPath()) ('kalino-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        # Windows PowerShell 5.1 offers what an old .NET did, which GitHub turns away: TLS 1.2 is added to it for this
        # run (the system's own choice, where that is what it goes by, has it already)
        if ($protocols -ne 0 -and -not ($protocols -band [Net.SecurityProtocolType]::Tls12)) {
            [Net.ServicePointManager]::SecurityProtocol = $protocols -bor [Net.SecurityProtocolType]::Tls12
        }
        $sums = Get-ReleaseFile $from 'SHA256SUMS' $work
        $package = Find-Package $sums $platform
        if (-not $package) { throw "The release at $from has no package for $platform." }
        $version = $package.Version
        $versions = Join-Path $env:LOCALAPPDATA 'Kalino'
        $folder = Join-Path $versions $version
        if (Test-Whole $folder $package.Sha) {
            Write-Output "Kalino $version is already here."
        } else {
            if ($from -match '^https?://') {
                Write-Output "Downloading Kalino $version for $platform..."
            } else {
                Write-Output "Installing Kalino $version for $platform from $from..."
            }
            $zip = Get-ReleaseFile $from $package.Name $work
            if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLower() -ne $package.Sha) {
                throw "$($package.Name) did not come as the release has it (its SHA-256 differs)."
            }
            Install-Folder $zip $folder $package.Sha
        }
        Set-UserPath $folder $versions
        $env:Path = "$folder;$env:Path"
        Write-Output "Kalino $version is in $folder, on your PATH. In a new terminal, run: kalino"
    } finally {
        [Net.ServicePointManager]::SecurityProtocol = $protocols
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Kalino

}
