param(
    [Parameter(Mandatory)][string]$Path,
    [Parameter(Mandatory)][string]$Version
)
$ErrorActionPreference = 'Stop'
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase((Resolve-Path -LiteralPath $Path).Path, 0)
function Read-MsiValue([string]$Query) {
    $view = $db.OpenView($Query)
    [void]$view.Execute()
    $row = $view.Fetch()
    if (!$row) { throw "Missing MSI record: $Query" }
    $row.StringData(1)
}
$template = $db.SummaryInformation(0).Property(7)
if ($template -notlike 'x64;*') { throw "Expected x64 MSI, got $template" }
foreach ($comp in 'MainExecutable', 'InstallLocationRegistry') {
    $attributes = Read-MsiValue "SELECT Attributes FROM Component WHERE Component='$comp'"
    if (!([int]$attributes -band 256)) { throw "$comp is not a 64-bit component" }
}
$product = Read-MsiValue "SELECT Value FROM Property WHERE Property='ProductVersion'"
$file = Read-MsiValue "SELECT Version FROM File WHERE File='ZiplynExe'"
if ($product -ne $Version -or $file -ne "$Version.0") {
    throw "Expected $Version, got MSI $product and ziplyn.exe $file"
}
$uiDir = Read-MsiValue "SELECT Value FROM Property WHERE Property='WIXUI_INSTALLDIR'"
if ($uiDir -ne 'INSTALLFOLDER') {
    throw "Expected WIXUI_INSTALLDIR=INSTALLFOLDER, got $uiDir"
}
$regLocator = Read-MsiValue "SELECT Name FROM RegLocator WHERE Signature_='FindSavedInstallFolder'"
if ($regLocator -ne 'InstallLocation') {
    throw "Expected RegLocator FindSavedInstallFolder for InstallLocation, got $regLocator"
}
$appSearch = Read-MsiValue "SELECT Property FROM AppSearch WHERE Signature_='FindSavedInstallFolder'"
if ($appSearch -ne 'SAVED_INSTALLFOLDER') {
    throw "Expected AppSearch mapping FindSavedInstallFolder -> SAVED_INSTALLFOLDER, got $appSearch"
}
function Get-MsiSequence([string]$Table, [string]$Action) {
    [int](Read-MsiValue "SELECT Sequence FROM $Table WHERE Action='$Action'")
}
foreach ($table in 'InstallUISequence', 'InstallExecuteSequence') {
    $save = Get-MsiSequence $table 'SaveCmdLineInstallFolder'
    $search = Get-MsiSequence $table 'AppSearch'
    $fromSaved = Get-MsiSequence $table 'SetFromSavedInstallFolder'
    $restore = Get-MsiSequence $table 'RestoreCmdLineInstallFolder'
    $cost = Get-MsiSequence $table 'CostInitialize'
    if (!($save -lt $search -and $search -lt $fromSaved -and $fromSaved -lt $restore -and $restore -lt $cost)) {
        throw "Invalid RememberProperty sequence in ${table}: Save=$save AppSearch=$search FromSaved=$fromSaved Restore=$restore Cost=$cost"
    }
}
$welcomeNext = Read-MsiValue "SELECT Argument FROM ControlEvent WHERE Dialog_='WelcomeDlg' AND Control_='Next' AND Event='NewDialog' AND Condition='NOT Installed'"
if ($welcomeNext -ne 'InstallDirDlg') {
    throw "Expected WelcomeDlg Next -> InstallDirDlg, got $welcomeNext"
}
$installDirBack = Read-MsiValue "SELECT Argument FROM ControlEvent WHERE Dialog_='InstallDirDlg' AND Control_='Back' AND Event='NewDialog'"
if ($installDirBack -ne 'WelcomeDlg') {
    throw "Expected InstallDirDlg Back -> WelcomeDlg, got $installDirBack"
}
if ((Get-MsiSequence 'InstallExecuteSequence' 'RegisterZiplyn') -le (Get-MsiSequence 'InstallExecuteSequence' 'InstallFiles')) {
    throw 'Registration must follow InstallFiles'
}
foreach ($action in 'UnregisterZiplyn','UnregisterZiplynInteractive') {
    if ((Get-MsiSequence 'InstallExecuteSequence' $action) -ge (Get-MsiSequence 'InstallExecuteSequence' 'RemoveFiles')) {
        throw "$action must precede RemoveFiles"
    }
}
Write-Host "Verified x64 MSI, version $Version, custom UI, RememberProperty and shell action sequencing."
