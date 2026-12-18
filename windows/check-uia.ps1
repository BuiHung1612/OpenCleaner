# Native UI Automation integration, on the hosted Windows desktop only. The only
# setting this changes is "Faster scans", restored below. Never invoke a cleanup.
param([Parameter(Mandatory=$true)][int]$AppProcessId)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$hwnd = (Get-Process -Id $AppProcessId).MainWindowHandle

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

# A sidebar page is selectable, has an actual focus target, and changes the page.
$history = Node 'History' $tab
$history.SetFocus()
Wait-Until { [System.Windows.Automation.AutomationElement]::FocusedElement.Current.Name -eq 'History' } 'native focus on History'
$history.GetCurrentPattern($select).Select()
Wait-Until { (Get-Process -Id $AppProcessId).MainWindowTitle -eq 'OpenCleaner - History' } 'History selection'
(Node 'Settings' $tab).GetCurrentPattern($select).Select()
$cleaning = Node 'Cleaning' $tab
$cleaning.GetCurrentPattern($select).Select()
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
