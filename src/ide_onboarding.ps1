$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$ae=[System.Windows.Automation.AutomationElement]
$scope=[System.Windows.Automation.TreeScope]::Descendants
function Find-Controls($root, $kind) {
    $condition = [System.Windows.Automation.PropertyCondition]::new($ae::ControlTypeProperty,[System.Windows.Automation.ControlType]::$kind)
    $root.FindAll($scope,$condition)
}

function Test-CurrentSwitch {
    [IO.File]::ReadAllText($env:AG_IDE_MARKER) -ceq $env:AG_IDE_JOB
}

# Only the built-in Agent and Settings documents served by the verified
# IDE hub qualify. Never send global input or act on a generic Continue.
function Complete-Onboarding($doc) {
    foreach ($dialog in (Find-Controls $doc Window)) {
        if ($dialog.Current.ClassName -notmatch '^agy-dialog( |$)') { continue }
        $heading = [System.Windows.Automation.PropertyCondition]::new($ae::NameProperty, 'Before you get started')
        if (!$dialog.FindFirst($scope,$heading)) { continue }
        $buttons = @(Find-Controls $dialog Button)
        $boxes = @(Find-Controls $dialog CheckBox)
        if ($buttons.Count -ne 1 -or $buttons[0].Current.Name -cne 'Continue' -or
            !$buttons[0].Current.IsEnabled -or $boxes.Count -ne 2 -or
            !$boxes[0].Current.Name.StartsWith('Help us improve Antigravity.') -or
            !$boxes[1].Current.Name.StartsWith('Stay up to date.')) { return 2 }
        foreach ($box in $boxes) {
            $state = $box.GetCurrentPropertyValue([System.Windows.Automation.TogglePattern]::ToggleStateProperty,$true)
            if ($state -isnot [System.Windows.Automation.ToggleState] -or
                $state -ne [System.Windows.Automation.ToggleState]::Off) { return 2 }
        }
        if (!(Test-CurrentSwitch)) { exit 0 }
        $buttons[0].GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        return 1
    }
    return 0
}

$owner = [System.Windows.Automation.PropertyCondition]::new($ae::ProcessIdProperty,[int]$env:AG_IDE_PID)
$origin = 'http://127.0.0.1:' + $env:AG_IDE_PORT
$label = 'Antigravity, Antigravity ' + [char]0x2014 + ' signed in as ' + $env:AG_IDE_EMAIL
$target = [System.Windows.Automation.PropertyCondition]::new($ae::NameProperty,$label,[System.Windows.Automation.PropertyConditionFlags]::IgnoreCase)
$ready = $null
$handled = $false
$matched = $false
$blocked = 0
$timer = [Diagnostics.Stopwatch]::StartNew()
do {
    if (!(Test-CurrentSwitch)) { exit 0 }
    $found = $false
    $loaded = $false
    $review = $false
    try {
        foreach ($root in $ae::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children,$owner)) {
            if (!$root.FindFirst($scope,$target)) { continue }
            $matched = $true
            foreach ($doc in (Find-Controls $root Document)) {
                if ($doc.Current.Name -cne 'Antigravity') { continue }
                $url = $doc.GetCurrentPropertyValue([System.Windows.Automation.ValuePattern]::ValueProperty)
                if ($url -isnot [string] -or $url.Split('?')[0] -cnotin @("$origin/","$origin/settings-standalone")) { continue }
                $loaded = $true
                $result = Complete-Onboarding $doc
                if ($result -eq 2) { $review = $true }
                if ($result -eq 1) { $found = $true }
            }
        }
    } catch [System.Windows.Automation.ElementNotAvailableException] {
        $found = $true
    }
    if (!$matched -and $timer.ElapsedMilliseconds -gt 3400) { exit 4 }
    if ($review) {
        $blocked++
        if ($blocked -ge 3) { exit 2 }
        $ready = $null
    } elseif ($found) { $handled = $true; $ready = $null }
    elseif ($loaded) {
        if ($null -eq $ready) { $ready = $timer.ElapsedMilliseconds }
        $elapsed = $timer.ElapsedMilliseconds - $ready
        if (($handled -and $elapsed -ge 120) -or $elapsed -ge 950) { exit 0 }
    } else { $ready = $null }
    Start-Sleep -Milliseconds 65
} while ($timer.ElapsedMilliseconds -lt 5500)
exit 3
