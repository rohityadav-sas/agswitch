# Run in Windows PowerShell 5.1. Simulate a valid download that exits silently.
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ("ag startup " + [guid]::NewGuid())
$previous = $env:AGSWITCH_INSTALL_DIR
$previousTerm = $env:TERM
try {
    # Exercise the mocked, non-interactive download even from a console.
    $env:TERM = "dumb"
    $env:AGSWITCH_INSTALL_DIR = Join-Path $root 'bin'
    [void][IO.Directory]::CreateDirectory($env:AGSWITCH_INSTALL_DIR)
    $fixture = Join-Path $root 'silent.exe'
    Add-Type -TypeDefinition 'public class Silent { public static int Main() { return 0; } }' -OutputAssembly $fixture -OutputType ConsoleApplication
    $checksum = (Get-FileHash -LiteralPath $fixture -Algorithm SHA256).Hash
    function Invoke-RestMethod {
        param($Uri, [switch]$UseBasicParsing)
        return "$checksum  ag-windows-x86_64.exe"
    }
    function Invoke-WebRequest {
        param($Uri, [switch]$UseBasicParsing, $OutFile)
        [IO.File]::Copy($fixture, $OutFile)
    }

    $installed = Join-Path $env:AGSWITCH_INSTALL_DIR 'ag.exe'
    [IO.File]::WriteAllText($installed, 'previous installation')
    try {
        & (Join-Path $PSScriptRoot '..\install.ps1')
        throw 'Installer accepted a silent executable.'
    } catch {
        if ($_.Exception.Message -notlike '*failed its startup check*') { throw }
    }
    if ([IO.File]::ReadAllText($installed) -ne 'previous installation') {
        throw 'Installer replaced the previous executable.'
    }
    if (@(Get-ChildItem -LiteralPath $env:AGSWITCH_INSTALL_DIR -Force).Count -ne 1) {
        throw 'Installer left temporary files behind.'
    }
} finally {
    $env:TERM = $previousTerm
    $env:AGSWITCH_INSTALL_DIR = $previous
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
