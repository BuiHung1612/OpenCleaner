# Native UI Automation integration, on the hosted Windows desktop only. The only
# setting this changes is "Faster scans", restored below. Never invoke a cleanup.
param([Parameter(Mandatory=$true)][int]$AppProcessId)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$hwnd = (Get-Process -Id $AppProcessId).MainWindowHandle
if ($hwnd -eq [IntPtr]::Zero) { throw 'OpenCleaner has no main window' }
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class UiaSmokeWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);
}
'@

function Node([string]$Name, [System.Windows.Automation.ControlType]$Role) {
    $nameCondition = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, $Name)
    $roleCondition = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::ControlTypeProperty, $Role)
    $condition = [System.Windows.Automation.AndCondition]::new($nameCondition, $roleCondition)
    for ($i = 0; $i -lt 50; $i++) {
        # Activation is lazy and replacing a view can invalidate old elements.
        $window = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
        $node = $window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
        if ($null -ne $node) { return $node }
        Start-Sleep -Milliseconds 120
    }
    throw "Missing UIA element: $Role / '$Name'"
}

function Wait-Until([scriptblock]$Probe, [string]$Description) {
    for ($i = 0; $i -lt 50; $i++) {
        if (& $Probe) { return }
        Start-Sleep -Milliseconds 120
    }
    throw "Timed out: $Description"
}

$tab = [System.Windows.Automation.ControlType]::TabItem
$checkbox = [System.Windows.Automation.ControlType]::CheckBox
$select = [System.Windows.Automation.SelectionItemPattern]::Pattern
$toggle = [System.Windows.Automation.TogglePattern]::Pattern
$invoke = [System.Windows.Automation.InvokePattern]::Pattern

# UIA SetFocus is not a request to take foreground focus from another program.
# Prove its effect in the target app: Enter after focusing History must navigate
# from Settings to History, not activate the previously focused control.
if ((Get-Process -Id $AppProcessId).MainWindowTitle -ne 'OpenCleaner - Settings') {
    throw 'The UIA smoke test must start on Settings'
}
$history = Node 'History' $tab
if (-not $history.Current.IsKeyboardFocusable) { throw 'History is not keyboard focusable' }
$history.SetFocus()
if ([UiaSmokeWindow]::GetForegroundWindow() -eq $hwnd) {
    Wait-Until {
        [UiaSmokeWindow]::GetForegroundWindow() -ne $hwnd -or $history.Current.HasKeyboardFocus
    } 'History HasKeyboardFocus while the main window has foreground focus'
}
if (-not [UiaSmokeWindow]::PostMessageW($hwnd, 0x0100, [IntPtr]13, [IntPtr]::Zero)) {
    throw 'Could not send Enter to the app'
}
Wait-Until { (Get-Process -Id $AppProcessId).MainWindowTitle -eq 'OpenCleaner - History' } 'Enter opened History after UIA SetFocus'
Write-Host 'UIA focus and keyboard activation passed.'

(Node 'Settings' $tab).GetCurrentPattern($select).Select()
Wait-Until { (Get-Process -Id $AppProcessId).MainWindowTitle -eq 'OpenCleaner - Settings' } 'Settings selection'
$cleaning = Node 'Cleaning' $tab
$cleaning.GetCurrentPattern($select).Select()
Wait-Until { $cleaning.GetCurrentPattern($select).Current.IsSelected } 'Cleaning tab selected'
Write-Host 'UIA page and settings tab selection passed.'
$fast = Node 'Faster scans' $checkbox
$pattern = $fast.GetCurrentPattern($toggle)
$old = $pattern.Current.ToggleState
try {
    $pattern.Toggle()
    Wait-Until { $pattern.Current.ToggleState -ne $old } 'checkbox state changed'
} finally {
    if ($pattern.Current.ToggleState -ne $old) {
        $pattern.Toggle()
        Wait-Until { $pattern.Current.ToggleState -eq $old } 'checkbox state restored'
    }
}
# Read-only navigation on the ephemeral runner. Neither action removes anything.
(Node 'Space Lens' $tab).GetCurrentPattern($select).Select()
$button = [System.Windows.Automation.ControlType]::Button
(Node 'This PC' $button).GetCurrentPattern($invoke).Invoke()
(Node 'Start Over' $button).GetCurrentPattern($invoke).Invoke()
[void](Node 'This PC' $button)
Write-Host 'UIA names, roles, focus, selection, toggle and invoke passed.'
