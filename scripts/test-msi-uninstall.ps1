# Inspect the built package. Never execute installer actions or touch the live service.
param([Parameter(Mandatory = $true)][string]$PackageFile)
$ErrorActionPreference = 'Stop'
$path = (Resolve-Path -LiteralPath $PackageFile).Path
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase($path, 0)

function Read-MsiRows([string]$Query) {
    $view = $db.OpenView($Query)
    try {
        [void]$view.Execute()
        while ($null -ne ($row = $view.Fetch())) { $row }
    } finally { [void]$view.Close() }
}

# Follow the service component's key file and the deferred action's data property.
# This checks the packaged command even if WiX changes generated action names.
$service = @(Read-MsiRows 'SELECT `Component_` FROM `ServiceInstall` WHERE `Name` = ''MoyAISandbox''')
$control = @(Read-MsiRows 'SELECT `Event`,`Wait` FROM `ServiceControl` WHERE `Name` = ''MoyAISandbox''')
if ($service.Count -ne 1 -or $control.Count -ne 1 -or
    !($control[0].IntegerData(1) -band 0x20) -or $control[0].IntegerData(2) -ne 1) {
    throw 'Uninstall must stop MoyAISandbox and wait.'
}
$component = Read-MsiRows 'SELECT `Component`,`KeyPath` FROM `Component`' |
    Where-Object { $_.StringData(1) -eq $service[0].StringData(1) }
$command = '"[#' + $component.StringData(2) + ']" --restore-labels'
$actions = @(Read-MsiRows 'SELECT `Action`,`Type`,`Source`,`Target` FROM `CustomAction`')
$set = @($actions | Where-Object { $_.IntegerData(2) -eq 51 -and $_.StringData(4) -ceq $command })
if ($set.Count -ne 1) { throw "Expected one property with command $command" }
$property = $set[0].StringData(1)
$restore = $set[0].StringData(3)
$action = $actions | Where-Object { $_.StringData(1) -ceq $restore }
# DLL, continue on error, synchronous deferred execution as the installer service.
if ($action.IntegerData(2) -ne (1 + 0x40 + 0x400 + 0x800) -or $action.StringData(4) -cne 'WixQuietExec') {
    throw 'Restoration must run elevated, log its output and allow removal to continue.'
}
$steps = @{}
foreach ($row in Read-MsiRows 'SELECT `Action`,`Condition`,`Sequence` FROM `InstallExecuteSequence`') {
    $steps[$row.StringData(1)] = [pscustomobject]@{ at = $row.IntegerData(3); condition = $row.StringData(2) }
}
if (!$steps.StopServices -or !$steps.RemoveFiles -or !$steps[$property] -or !$steps[$restore] -or
    $steps[$property].at -ge $steps[$restore].at -or
    $steps.StopServices.at -ge $steps[$restore].at -or $steps[$restore].at -ge $steps.RemoveFiles.at) {
    throw 'Expected the command after StopServices and before RemoveFiles.'
}

# Option 1 isolates the session from installed products and prevents machine changes.
$session = $installer.OpenPackage($path, 1)
function Test-RemovalCondition([string]$Name, [string]$Installed, [string]$Remove, [string]$Upgrade, [int]$Expected) {
    $session.Property('Installed') = $Installed
    $session.Property('REMOVE') = $Remove
    $session.Property('UPGRADINGPRODUCTCODE') = $Upgrade
    if ($session.EvaluateCondition($steps[$restore].condition) -ne $Expected) {
        throw "Wrong restoration decision for $Name"
    }
    if ($Expected -and $steps[$property].condition -and
        $session.EvaluateCondition($steps[$property].condition) -ne 1) {
        throw "Missing command for $Name"
    }
    Write-Output "$Name passed"
}

Test-RemovalCondition 'Uninstall' '1' 'ALL' '' 1
Test-RemovalCondition 'Upgrade removing the old product' '1' 'ALL' '{655CC7A8-7796-4031-BC26-5CA55688CD18}' 0
Test-RemovalCondition 'Install' '' '' '' 0
Test-RemovalCondition 'Maintenance' '1' '' '' 0
Test-RemovalCondition 'Partial removal' '1' 'Desktop' '' 0
