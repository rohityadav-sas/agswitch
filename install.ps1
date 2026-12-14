# Install the latest ag release on Windows (x64).
#
#   irm https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.ps1 | iex
#   .\install.ps1 vX.Y.Z
#
# Windows support is experimental. Linux is the fully tested platform.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repo = 'rohityadav-sas/agswitch'
$Asset = 'ag-windows-x86_64.exe'
$InstallDir = if ($env:AGSWITCH_INSTALL_DIR) {
    $env:AGSWITCH_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'Programs\ag'
}
$Version = if ($args.Count -ge 1 -and $args[0]) {
    $args[0].TrimStart('v')
} else {
    'latest'
}
$Base = if ($Version -eq 'latest') {
    "https://github.com/$Repo/releases/latest/download"
} else {
    "https://github.com/$Repo/releases/download/v$Version"
}

function Get-AgVersion([string]$Path) {
    if (-not (Test-Path $Path)) { return '' }
    try {
        $v = (& $Path --version 2>$null | Out-String).Trim()
        if ($v -match '^ag\s+(\S+)$') { return $Matches[1] }
    } catch {}
    return ''
}

function Get-WithRetry([string]$Url, [string]$OutFile) {
    for ($i = 1; $i -le 3; $i++) {
        try {
            Invoke-WebRequest $Url -OutFile $OutFile -UseBasicParsing
            return
        } catch {
            if ($i -eq 3) { throw }
            Write-Host "  download failed, retrying ($i/2)..."
            Start-Sleep -Seconds 2
        }
    }
}

$Tmp = Join-Path ([IO.Path]::GetTempPath()) ("ag-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
    $arch = if ($env:PROCESSOR_ARCHITEW6432) {
        $env:PROCESSOR_ARCHITEW6432
    } else {
        $env:PROCESSOR_ARCHITECTURE
    }
    if ($arch -ne 'AMD64' -and $arch -ne 'ARM64') {
        throw "unsupported architecture: $arch"
    }

    $oldVer = Get-AgVersion (Join-Path $InstallDir 'ag.exe')
    $Download = Join-Path $Tmp $Asset
    $Label = if ($Version -eq 'latest') { 'latest' } else { "v$Version" }
    Write-Host "Downloading ag ($Label) for Windows x64..."
    Get-WithRetry "$Base/$Asset" $Download
    Get-WithRetry "$Base/SHA256SUMS" (Join-Path $Tmp 'SHA256SUMS')

    $line = Get-Content (Join-Path $Tmp 'SHA256SUMS') |
        Where-Object { $_ -match " $([regex]::Escape($Asset))$" } |
        Select-Object -First 1
    if (-not $line) { throw "SHA256SUMS has no entry for $Asset" }
    $expected = ($line -split '\s+')[0]
    $actual = (Get-FileHash $Download -Algorithm SHA256).Hash
    if ($actual -ne $expected.ToUpperInvariant()) {
        throw 'checksum mismatch, refusing to install a corrupted download'
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Move-Item $Download (Join-Path $InstallDir 'ag.exe') -Force
    Copy-Item (Join-Path $InstallDir 'ag.exe') (Join-Path $InstallDir 'agswitch.exe') -Force

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $Parts = @($UserPath -split ';' | Where-Object { $_ })
    if ($Parts -notcontains $InstallDir) {
        [Environment]::SetEnvironmentVariable(
            'Path',
            (($Parts + $InstallDir) -join ';'),
            'User'
        )
        Write-Host "Added $InstallDir to your user PATH. Restart the terminal once."
    }
    if (@($env:Path -split ';') -notcontains $InstallDir) {
        $env:Path = "$env:Path;$InstallDir"
    }

    $newVer = Get-AgVersion (Join-Path $InstallDir 'ag.exe')
    $note = if ($oldVer -and $newVer -and $oldVer -ne $newVer) {
        " (updated from $oldVer)"
    } else {
        ''
    }
    Write-Host "Installed ag $(if ($newVer) { $newVer } else { $Label }) to $InstallDir\ag.exe$note"
    & (Join-Path $InstallDir 'ag.exe') --version
} catch {
    Write-Host "error: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
} finally {
    Remove-Item $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}
