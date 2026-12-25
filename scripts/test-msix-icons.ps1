# Windows PowerShell, Developer Mode. Test only a locally built Ziplyn Store package.
# Register a temporary identity and synthetic extensions, leaving real defaults alone.
param([Parameter(Mandatory)][string]$Package)
$ErrorActionPreference = 'Stop'
$identity = 'AstralLab.Ziplyn.IconCheck'
if (Get-AppxPackage -Name $identity) { throw 'Test package already registered' }
$root = Join-Path $env:LOCALAPPDATA 'Ziplyn-DevCheck'
$stage = Join-Path $root ('msix-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage -Force | Out-Null
try {
    & makeappx.exe unpack /o /p $Package /d $stage | Out-Null
    if ($LASTEXITCODE) { throw 'MSIX unpack failed' }
    $path = Join-Path $stage 'AppxManifest.xml'
    [xml]$xml = Get-Content -LiteralPath $path -Raw -Encoding UTF8
    if ($xml.Package.Identity.Name -ne 'AstralLab.Ziplyn') { throw 'Expected Ziplyn MSIX' }
    $xml.Package.Identity.Name = $identity
    foreach ($item in @($xml.SelectNodes("//*[local-name()='Extension']"))) {
        if ($item.Category -ne 'windows.fileTypeAssociation') {
            [void]$item.ParentNode.RemoveChild($item)
        }
    }
    $types = $xml.SelectNodes("//*[local-name()='FileType']")
    if ($types.Count -ne 32) { throw 'Expected 32 file types' }
    foreach ($type in $types) {
        $type.InnerText = '.ziplyncheck' + $type.InnerText.TrimStart('.')
    }
    $xml.Save($path)
    foreach ($name in 'AppxBlockMap.xml','[Content_Types].xml','AppxSignature.p7x') {
        $item = Join-Path $stage $name
        if (Test-Path -LiteralPath $item) { Remove-Item -LiteralPath $item }
    }
    Add-AppxPackage -Register $path
    $icons = foreach ($key in [Microsoft.Win32.Registry]::ClassesRoot.GetSubKeyNames()) {
        if ($key -notlike 'AppX*') { continue }
        $value = [Microsoft.Win32.Registry]::GetValue("HKEY_CLASSES_ROOT\$key\DefaultIcon",'','')
        if ($value -and $value.StartsWith("$stage\Assets\Files\",[StringComparison]::OrdinalIgnoreCase)) {
            if (!(Test-Path -LiteralPath $value)) { throw "Missing $value" }
            $argsTemplate = [Microsoft.Win32.Registry]::GetValue("HKEY_CLASSES_ROOT\$key\shell\open",'Parameters','')
            if ($argsTemplate -ne '--association "%1"') { throw "Missing association action on $key" }
            $value
        }
    }
    if (@($icons | Sort-Object -Unique).Count -ne 32) { throw 'Expected 32 distinct DefaultIcon paths' }
    Write-Host 'PASS: 32 distinct MSIX file icons registered'
} finally {
    Get-AppxPackage -Name $identity | Where-Object InstallLocation -eq $stage | Remove-AppxPackage
    if ((Split-Path $stage) -eq $root) { Remove-Item -LiteralPath $stage -Recurse -Force }
}
