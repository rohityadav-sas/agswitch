# Keep the raw registry value so entries such as %USERPROFILE% stay intact.
$ErrorActionPreference = 'Stop'
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
if (!$key) { exit 0 }
try {
    $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if (!$raw) { exit 0 }
    $keep = @($raw -split ';' | Where-Object {
        [Environment]::ExpandEnvironmentVariables($_.Trim().Trim('"')).TrimEnd('\') -ine $env:AG_REMOVE_DIR.TrimEnd('\')
    })
    $new = $keep -join ';'
    if ($new -cne $raw) {
        $key.SetValue('Path', $new, $key.GetValueKind('Path'))
        Add-Type -Namespace AgSwitch -Name Notify -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll",CharSet=System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hwnd,uint msg,System.UIntPtr wParam,string lParam,uint flags,uint timeout,out System.UIntPtr result);
'@
        $result = [UIntPtr]::Zero
        [void][AgSwitch.Notify]::SendMessageTimeout([IntPtr]65535,0x1a,[UIntPtr]::Zero,'Environment',2,1000,[ref]$result)
    }
} finally { $key.Dispose() }
