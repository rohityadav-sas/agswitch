# Install ag for the current Windows user from the latest GitHub release.
# Run in a child scope so piping the script to iex leaves preferences alone.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    if ($arch -ne 'AMD64') { throw 'This installer requires Windows x64.' }

    $base = 'https://github.com/rohityadav-sas/agswitch/releases/latest/download'
    $asset = 'ag-windows-x86_64.exe'
    $bin = if ($env:AGSWITCH_INSTALL_DIR) { $env:AGSWITCH_INSTALL_DIR } else {
        Join-Path $env:LOCALAPPDATA 'Programs\agswitch'
    }
    $bin = [IO.Directory]::CreateDirectory($bin).FullName
    $dest = Join-Path $bin 'ag.exe'
    $temp = Join-Path $bin ('.ag-' + [guid]::NewGuid().ToString('N') + '.exe')
    try {
        Write-Host 'Downloading ag for Windows x64...'
        $sums = Invoke-RestMethod -Uri "$base/SHA256SUMS" -UseBasicParsing
        $entries = @($sums -split '\r?\n' | Where-Object { $_ -match '^[a-f0-9]{64}  ag-windows-x86_64\.exe$' })
        if ($entries.Count -ne 1) { throw "Missing or ambiguous checksum for $asset." }
        Invoke-WebRequest -Uri "$base/$asset" -UseBasicParsing -OutFile $temp
        if ((Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash -ne $entries[0].Substring(0, 64)) {
            throw 'SHA-256 mismatch. The download was not installed.'
        }
        # A checksum can match even when Windows cannot load the executable.
        $version = & $temp --version
        $code = $LASTEXITCODE
        if ($code -ne 0 -or [string]$version -cnotmatch '^ag [0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?$') {
            throw ('Downloaded ag failed its startup check (exit 0x{0:X8}). Existing installation unchanged.' -f $code)
        }
        if ([IO.File]::Exists($dest)) {
            [IO.File]::Replace($temp, $dest, [NullString]::Value)
        } else {
            [IO.File]::Move($temp, $dest)
        }
    } finally {
        if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Force }
    }

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $bin) {
        # Remember that this installer added a custom directory to PATH.
        $marker = Join-Path $bin '.agswitch-path'
        if (!(Test-Path -LiteralPath $marker)) {
            [IO.File]::WriteAllText($marker, 'agswitch-v1')
        }
        [Environment]::SetEnvironmentVariable('Path', ("$userPath;$bin").TrimStart(';'), 'User')
    }
    if (($env:Path -split ';') -notcontains $bin) { $env:Path = "$bin;$env:Path" }
    Write-Host "Installed $dest"
    Write-Host $version
}
