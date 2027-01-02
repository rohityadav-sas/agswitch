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
    function Format-Size([double]$bytes) {
        if ($bytes -lt 1000) { return ('{0} B' -f [math]::Floor($bytes)) }
        if ($bytes -lt 1000000) { return ('{0} KB' -f [math]::Floor($bytes / 1000)) }
        return ('{0:F2} MB' -f ($bytes / 1000000))
    }

    function Show-Download([switch]$Done) {
        $ms = $clock.ElapsedMilliseconds
        $solid = $null
        $rate = if (!$Done -and ($ms - $changed) -ge 3000) { 'waiting...' } else {
            (Format-Size ($received * 1000.0 / [math]::Max(1.0, [double]$ms))) + '/s'
        }
        $width = [Console]::WindowWidth
        if (!$width) { $width = 80 }
        $length = if ($Done) { $received } else { $total }
        $spinner = '|/-\'[[int]($ms / 150) % 4]
        if (!$Done -and (!$length -or $received -gt $length)) {
            $text = if (!$received) { 'Connecting...' } else { "$(Format-Size $received)   $rate" }
            $line = "  $spinner $text"
        } else {
            $pct = if ($Done) { 100 } else { [math]::Min(99.0, [math]::Floor(100.0 * $received / $length)) }
            $blocks = if ($width -lt 65) { 10 } else { 20 }
            $filled = [int][math]::Floor($pct * $blocks / 100)
            # Windows PowerShell can encode these glyphs as question marks.
            # Leave the caller's console code page unchanged.
            if ([Console]::Error.Encoding.CodePage -eq 65001) {
                $solid = ([string][char]0x25b0) * $filled
                $empty = ([string][char]0x25b1) * ($blocks - $filled)
            } else {
                $solid = '#' * $filled
                $empty = '-' * ($blocks - $filled)
            }
            $amount = if ($width -ge 51) { "   $(Format-Size $received) / $(Format-Size $length)" }
            $line = '  {0}{1}  {2,3}%{3}   {4}' -f $solid, $empty, $pct, $amount, $rate
        }
        $line = $line.PadRight([math]::Min(65, $width - 1))
        if ($solid -and !$env:NO_COLOR -and $Host.UI.SupportsVirtualTerminal) {
            $esc = [char]27
            $line = $line.Replace($solid, "${esc}[32m$solid${esc}[0m")
            if ($empty) { $line = $line.Replace($empty, "${esc}[2m$empty${esc}[0m") }
        }
        [Console]::Error.Write("`r$line")
    }

    function Save-Download {
        if ([Console]::IsOutputRedirected -or [Console]::IsErrorRedirected -or $env:TERM -eq 'dumb') {
            Invoke-WebRequest -Uri "$base/$asset" -UseBasicParsing -OutFile $temp
            return
        }
        Add-Type -AssemblyName System.Net.Http
        $client = [Net.Http.HttpClient]::new()
        $response = $file = $null
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $changed = $received = $total = 0L
        try {
            $task = $client.GetAsync("$base/$asset", [Net.Http.HttpCompletionOption]::ResponseHeadersRead)
            while (!$task.Wait(150)) { Show-Download }
            $response = $task.GetAwaiter().GetResult()
            [void]$response.EnsureSuccessStatusCode()
            $total = [long]$response.Content.Headers.ContentLength
            $stream = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
            $file = [IO.File]::Create($temp)
            $buffer = [byte[]]::new(65536)
            $drawn = 0
            while ($true) {
                $read = $stream.ReadAsync($buffer, 0, $buffer.Length)
                while (!$read.Wait(150)) { Show-Download }
                $count = $read.GetAwaiter().GetResult()
                if (!$count) { break }
                $file.Write($buffer, 0, $count)
                $received += $count
                $changed = $clock.ElapsedMilliseconds
                if ($changed - $drawn -ge 150) { Show-Download; $drawn = $changed }
            }
            if ($total -and $received -ne $total) { throw 'Incomplete download.' }
            Show-Download -Done
        } finally {
            [Console]::Error.WriteLine()
            if ($file) { $file.Dispose() }
            if ($response) { $response.Dispose() }
            $client.Dispose()
        }
    }

    try {
        Write-Host 'Downloading ag for Windows x64...'
        Save-Download
        $sums = Invoke-RestMethod -Uri "$base/SHA256SUMS" -UseBasicParsing
        $entries = @($sums -split '\r?\n' | Where-Object { $_ -match '^[a-f0-9]{64}  ag-windows-x86_64\.exe$' })
        if ($entries.Count -ne 1) { throw "Missing or ambiguous checksum for $asset." }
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
