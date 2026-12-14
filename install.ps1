# Install the latest ag release on Windows (x64).
#
#   irm https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.ps1 | iex
#   .\install.ps1 v1.0.0
#
# Windows support is experimental in 1.0.0. Linux is the fully tested platform.
$ErrorActionPreference = 'Stop'

$Repo = 'rohityadav-sas/agswitch'
$Version = if ($args.Count -ge 1 -and $args[0]) {
    $args[0].TrimStart('v')
} else {
    (Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest").tag_name.TrimStart('v')
}
$Asset = "ag-v$Version-x86_64-pc-windows-msvc.zip"
$Base = "https://github.com/$Repo/releases/download/v$Version"
$InstallDir = if ($env:AGSWITCH_INSTALL_DIR) {
    $env:AGSWITCH_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA 'Programs\ag'
}

$Tmp = Join-Path ([IO.Path]::GetTempPath()) ("ag-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Tmp | Out-Null
try {
    $Zip = Join-Path $Tmp $Asset
    Write-Host "Downloading ag v$Version..."
    Invoke-WebRequest "$Base/$Asset" -OutFile $Zip

    try {
        $Sums = (Invoke-WebRequest "$Base/checksums.txt" -UseBasicParsing).Content
        $Expected = ($Sums -split "`n" |
            Where-Object { $_ -match "  $([regex]::Escape($Asset))\s*$" } |
            Select-Object -First 1) -replace '\s+.*$', ''
        if ($Expected) {
            $Actual = (Get-FileHash $Zip -Algorithm SHA256).Hash
            if ($Actual -ne $Expected.Trim().ToUpperInvariant()) {
                throw "checksum verification failed"
            }
        }
    } catch {
        if ($_.Exception.Message -eq "checksum verification failed") { throw }
    }

    Expand-Archive -Path $Zip -DestinationPath $Tmp -Force
    $Exe = Join-Path $Tmp 'ag.exe'
    if (-not (Test-Path $Exe)) { throw "release archive did not contain ag.exe" }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item $Exe (Join-Path $InstallDir 'ag.exe') -Force
    Copy-Item $Exe (Join-Path $InstallDir 'agswitch.exe') -Force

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
    Write-Host "Installed ag to $InstallDir\ag.exe"
    & (Join-Path $InstallDir 'ag.exe') --version
} finally {
    Remove-Item $Tmp -Recurse -Force -ErrorAction SilentlyContinue
}
