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
$attributes = Read-MsiValue "SELECT Attributes FROM Component WHERE Component='MainExecutable'"
if (!([int]$attributes -band 256)) { throw 'MainExecutable is not a 64-bit component' }
$product = Read-MsiValue "SELECT Value FROM Property WHERE Property='ProductVersion'"
$file = Read-MsiValue "SELECT Version FROM File WHERE File='ZiplynExe'"
if ($product -ne $Version -or $file -ne "$Version.0") {
    throw "Expected $Version, got MSI $product and ziplyn.exe $file"
}
function Get-MsiSequence([string]$Action) {
    [int](Read-MsiValue "SELECT Sequence FROM InstallExecuteSequence WHERE Action='$Action'")
}
if ((Get-MsiSequence RegisterZiplyn) -le (Get-MsiSequence InstallFiles)) {
    throw 'Registration must follow InstallFiles'
}
foreach ($action in 'UnregisterZiplyn','UnregisterZiplynInteractive') {
    if ((Get-MsiSequence $action) -ge (Get-MsiSequence RemoveFiles)) {
        throw "$action must precede RemoveFiles"
    }
}
Write-Host "Verified x64 MSI, version $Version and shell action sequencing."
