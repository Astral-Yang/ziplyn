# For clean Windows runners only. Does not change UserChoice or select defaults.
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'
$msi = (Resolve-Path -LiteralPath $Path).Path
$defaultExe = Join-Path $env:LOCALAPPDATA 'Programs\Ziplyn\ziplyn.exe'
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
function Assert-ZiplynAbsent([string]$ExpectedExe = $defaultExe) {
    foreach ($key in $keys + @($ExpectedExe)) {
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
function Assert-ZiplynInstalled([string]$InstallDir) {
    $exe = Join-Path $InstallDir 'ziplyn.exe'
    if (!(Test-Path -LiteralPath $exe)) { throw "Missing installed EXE at $exe" }
    $saved = (Get-ItemProperty -LiteralPath 'HKCU:\Software\Ziplyn' -ErrorAction Stop).InstallLocation
    if (!$saved -or $saved.TrimEnd('\') -ine $InstallDir.TrimEnd('\')) {
        throw "Unexpected InstallLocation registry value: '$saved' (expected '$InstallDir')"
    }
    foreach ($ext in $extensions) {
        $icon = (Get-Item -LiteralPath "$classes\Ziplyn$ext\DefaultIcon").GetValue('')
        if (!$icon.StartsWith('"' + $exe + '",-', [StringComparison]::OrdinalIgnoreCase)) {
            throw "Invalid icon for $ext ($icon)"
        }
    }
}
function Invoke-ZiplynMsi([string]$Mode, [string]$ExtraArgs = '') {
    $log = Join-Path $env:TEMP "ziplyn-msi-$Mode-$([guid]::NewGuid().ToString('N').Substring(0,8)).log"
    $argList = "/$Mode ""$msi"" $ExtraArgs /qn /norestart /L*v ""$log"""
    $process = Start-Process msiexec.exe -ArgumentList $argList -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode) { throw "MSI /$Mode failed ($($process.ExitCode)), see $log" }
}

# 1. Default install path cycle
Assert-ZiplynAbsent
Invoke-ZiplynMsi i
try {
    Assert-ZiplynInstalled (Join-Path $env:LOCALAPPDATA 'Programs\Ziplyn')
} finally {
    Invoke-ZiplynMsi x
}
Assert-ZiplynAbsent

# 2. Custom INSTALLFOLDER with spaces + reinstall/upgrade without INSTALLFOLDER retains path
$customDir = Join-Path $env:TEMP ("Ziplyn Custom MSI " + [guid]::NewGuid().ToString('N').Substring(0,8))
$customExe = Join-Path $customDir 'ziplyn.exe'
try {
    Invoke-ZiplynMsi i "INSTALLFOLDER=""$customDir"""
    Assert-ZiplynInstalled $customDir
    # Re-run without INSTALLFOLDER to verify RememberProperty keeps the custom directory.
    Invoke-ZiplynMsi i 'REINSTALL=ALL REINSTALLMODE=omus'
    Assert-ZiplynInstalled $customDir
    if (Test-Path -LiteralPath $defaultExe) {
        throw "Default install directory unexpectedly populated during custom MSI test: $defaultExe"
    }
} finally {
    Invoke-ZiplynMsi x
}
Assert-ZiplynAbsent $customExe
if (Test-Path -LiteralPath $customDir) {
    Remove-Item -LiteralPath $customDir -Recurse -Force -ErrorAction SilentlyContinue
}

# 3. Explicit CLI INSTALLFOLDER must override pre-existing HKCU InstallLocation (RememberProperty priority)
$staleDir = Join-Path $env:TEMP ("Ziplyn Stale MSI " + [guid]::NewGuid().ToString('N').Substring(0,8))
$overrideDir = Join-Path $env:TEMP ("Ziplyn Override MSI " + [guid]::NewGuid().ToString('N').Substring(0,8))
$overrideExe = Join-Path $overrideDir 'ziplyn.exe'
New-Item -ItemType Directory -Force -Path 'HKCU:\Software\Ziplyn' | Out-Null
New-ItemProperty -LiteralPath 'HKCU:\Software\Ziplyn' -Name 'InstallLocation' -PropertyType String -Value $staleDir -Force | Out-Null
try {
    Invoke-ZiplynMsi i "INSTALLFOLDER=""$overrideDir"""
    Assert-ZiplynInstalled $overrideDir
    if (Test-Path -LiteralPath $staleDir) {
        throw "Stale registry directory was unexpectedly populated: $staleDir"
    }
    if (Test-Path -LiteralPath $defaultExe) {
        throw "Default install directory unexpectedly populated during override MSI test: $defaultExe"
    }
} finally {
    Invoke-ZiplynMsi x
}
Assert-ZiplynAbsent $overrideExe
if (Test-Path -LiteralPath $overrideDir) {
    Remove-Item -LiteralPath $overrideDir -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host 'Verified MSI default, custom-path, CLI-override-over-registry installation, 32 icon registrations, RememberProperty and clean removal.'
