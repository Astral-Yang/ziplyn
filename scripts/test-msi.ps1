# For clean Windows runners only. Does not change UserChoice or select defaults.
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'
$msi = (Resolve-Path -LiteralPath $Path).Path
$exe = Join-Path $env:LOCALAPPDATA 'Programs\Ziplyn\ziplyn.exe'
$classes = 'HKCU:\Software\Classes'
$keys = @(
    'HKCU:\Software\Ziplyn',
    "$classes\Applications\ziplyn.exe",
    "$classes\AllFilesystemObjects\shell\Ziplyn",
    "$classes\Ziplyn.Archive"
)
$extensions = @(Get-ChildItem "$PSScriptRoot\..\packaging\icons\files\*.ico" |
    ForEach-Object { '.' + $_.BaseName })
if ($extensions.Count -ne 32) { throw 'Expected 32 file icons' }
function Assert-ZiplynAbsent {
    foreach ($key in $keys + @($exe)) {
        if (Test-Path -LiteralPath $key) { throw "Unexpected Ziplyn entry: $key" }
    }
    if ((Get-ItemProperty 'HKCU:\Software\RegisteredApplications' -ErrorAction SilentlyContinue).Ziplyn) {
        throw 'Ziplyn remains registered'
    }
    foreach ($ext in $extensions) {
        $id = "Ziplyn$ext"
        if (Test-Path -LiteralPath "$classes\$id") { throw "Found $id" }
        $key = Get-Item -LiteralPath "$classes\$ext" -ErrorAction SilentlyContinue
        if ($key -and $key.GetValue('') -like 'Ziplyn.*') { throw "Found Ziplyn default for $ext" }
        $open = Get-Item -LiteralPath "$classes\$ext\OpenWithProgids" -ErrorAction SilentlyContinue
        if ($open -and ($open.GetValueNames() -like 'Ziplyn.*')) { throw "Found Ziplyn OpenWith for $ext" }
    }
}
function Invoke-ZiplynMsi([string]$Mode) {
    $log = Join-Path $env:TEMP "ziplyn-msi-$Mode.log"
    $process = Start-Process msiexec.exe -ArgumentList "/$Mode ""$msi"" /qn /norestart /L*v ""$log""" -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode) { throw "MSI /$Mode failed ($($process.ExitCode)), see $log" }
}
Assert-ZiplynAbsent
Invoke-ZiplynMsi i
try {
    if (!(Test-Path -LiteralPath $exe)) { throw 'Missing installed EXE' }
    foreach ($ext in $extensions) {
        $icon = (Get-Item -LiteralPath "$classes\Ziplyn$ext\DefaultIcon").GetValue('')
        if (!$icon.StartsWith('"' + $exe + '",-', [StringComparison]::OrdinalIgnoreCase)) {
            throw "Invalid icon for $ext ($icon)"
        }
    }
} finally {
    Invoke-ZiplynMsi x
}
Assert-ZiplynAbsent
Write-Host 'Verified MSI installation, 32 icon registrations and removal.'
