# Build Ziplyn Store MSIX (full package) or Sparse MSIX (External Location for NSIS/MSI).
# Example:
#   pwsh packaging/windows/msix/package-msix.ps1 -Mode store -Version 1.0.1 -BinDir target/x86_64-pc-windows-msvc/release -OutFile dist/Ziplyn-1.0.1-x64.msix
#   pwsh packaging/windows/msix/package-msix.ps1 -Mode sparse -Version 1.0.1 -OutFile dist/ZiplynShell-1.0.1-x64.msix [-Publisher "CN=..."]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('store', 'sparse')]
    [string]$Mode,

    [Parameter(Mandatory = $true)]
    [string]$Version,

    [string]$Arch = 'x64',

    [string]$BinDir = 'target\x86_64-pc-windows-msvc\release',

    [string]$Publisher = 'CN=Astral Lab, OID.2.25.311729368913984317654407730594956997722=1',

    [Parameter(Mandatory = $true)]
    [string]$OutFile
)

$ErrorActionPreference = 'Stop'

$makeappx = Get-Command makeappx.exe -CommandType Application -ErrorAction SilentlyContinue |
    Select-Object -ExpandProperty Source -First 1
if (-not $makeappx) {
    $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $kitsRoot) {
        $makeappx = Get-ChildItem -Path $kitsRoot -Filter 'makeappx.exe' -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\makeappx\.exe$' } |
            Sort-Object FullName -Descending |
            Select-Object -ExpandProperty FullName -First 1
    }
}
if (-not $makeappx) {
    throw 'makeappx.exe not found. Install the Windows 10/11 SDK.'
}

$msixRoot = $PSScriptRoot
$repoRoot = (Resolve-Path (Join-Path $msixRoot '..\..\..')).Path
$stage = Join-Path ([IO.Path]::GetTempPath()) ("ziplyn-msix-$Mode-" + [guid]::NewGuid().ToString('N'))
$priConfig = $null

try {
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item -Path (Join-Path $msixRoot 'Assets') -Destination (Join-Path $stage 'Assets') -Recurse

    $template = if ($Mode -eq 'store') {
        Join-Path $msixRoot 'AppxManifest.store.xml'
    } else {
        Join-Path $msixRoot 'AppxManifest.sparse.xml'
    }

    $manifest = (Get-Content -LiteralPath $template -Raw -Encoding UTF8) `
        -replace '__VERSION__', $Version `
        -replace '__ARCH__', $Arch `
        -replace '__PUBLISHER__', $Publisher

    [IO.File]::WriteAllText(
        (Join-Path $stage 'AppxManifest.xml'),
        $manifest,
        (New-Object System.Text.UTF8Encoding($false))
    )

    if ($Mode -eq 'store') {
        $makepri = Join-Path (Split-Path -Parent $makeappx) 'makepri.exe'
        if (-not (Test-Path -LiteralPath $makepri -PathType Leaf)) {
            $makepri = Get-Command makepri.exe -CommandType Application -ErrorAction SilentlyContinue |
                Select-Object -ExpandProperty Source -First 1
        }
        if (-not $makepri) {
            $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
            if (Test-Path -LiteralPath $kitsRoot) {
                $makepri = Get-ChildItem -Path $kitsRoot -Filter 'makepri.exe' -Recurse -ErrorAction SilentlyContinue |
                    Where-Object { $_.FullName -match '\\x64\\makepri\.exe$' } |
                    Sort-Object FullName -Descending |
                    Select-Object -ExpandProperty FullName -First 1
            }
        }
        if (-not $makepri) {
            throw 'makepri.exe not found. Install the Windows 10/11 SDK.'
        }

        python (Join-Path $repoRoot 'packaging/file_icons.py') msix $stage
        if ($LASTEXITCODE -ne 0) { throw 'Failed to generate MSIX file associations' }

        # Build a single unified resources.pri so Explorer picks up unplated targetsize icons.
        $priConfig = Join-Path ([IO.Path]::GetTempPath()) ("ziplyn-priconfig-" + [guid]::NewGuid().ToString('N') + '.xml')
        & $makepri createconfig /cf $priConfig /dq en-US /pv 10.0.0 /o
        if ($LASTEXITCODE -ne 0) {
            throw "makepri createconfig failed with exit code $LASTEXITCODE"
        }
        [xml]$priXml = Get-Content -LiteralPath $priConfig -Raw -Encoding UTF8
        foreach ($node in @($priXml.SelectNodes("//*[local-name()='packaging']"))) {
            [void]$node.ParentNode.RemoveChild($node)
        }
        $priXml.Save($priConfig)
        $priOut = Join-Path $stage 'resources.pri'
        & $makepri new /pr $stage /cf $priConfig /mn (Join-Path $stage 'AppxManifest.xml') /of $priOut /o
        if ($LASTEXITCODE -ne 0) {
            throw "makepri new failed with exit code $LASTEXITCODE"
        }
        if (-not (Test-Path -LiteralPath $priOut -PathType Leaf) -or (Get-Item -LiteralPath $priOut).Length -eq 0) {
            throw "Empty or missing resources.pri output: $priOut"
        }

        $exePath = Join-Path $BinDir 'ziplyn.exe'
        $dllPath = Join-Path $BinDir 'ziplyn_shell_ext.dll'
        if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
            throw "Missing ziplyn.exe at $exePath"
        }
        if (-not (Test-Path -LiteralPath $dllPath -PathType Leaf)) {
            throw "Missing ziplyn_shell_ext.dll at $dllPath"
        }
        Copy-Item -LiteralPath $exePath -Destination (Join-Path $stage 'ziplyn.exe')
        Copy-Item -LiteralPath $dllPath -Destination (Join-Path $stage 'ziplyn_shell_ext.dll')
        foreach ($doc in @('LICENSE', 'NOTICE', 'THIRD_PARTY_LICENSES.md')) {
            $docPath = Join-Path $repoRoot $doc
            if (Test-Path -LiteralPath $docPath -PathType Leaf) {
                Copy-Item -LiteralPath $docPath -Destination (Join-Path $stage $doc)
            }
        }
    }

    $outParent = Split-Path -Parent $OutFile
    if ($outParent) {
        New-Item -ItemType Directory -Force -Path $outParent | Out-Null
    }
    if (Test-Path -LiteralPath $OutFile) {
        Remove-Item -LiteralPath $OutFile -Force
    }

    $packArgs = @('pack', '/o', '/d', $stage, '/p', $OutFile)
    if ($Mode -eq 'sparse') {
        $packArgs += '/nv'
    }
    & $makeappx @packArgs
    if ($LASTEXITCODE -ne 0) {
        throw "makeappx pack failed with exit code $LASTEXITCODE"
    }
    if (-not (Test-Path -LiteralPath $OutFile -PathType Leaf) -or (Get-Item -LiteralPath $OutFile).Length -eq 0) {
        throw "Empty or missing MSIX output: $OutFile"
    }
    Write-Host "Packed $Mode MSIX: $OutFile ($((Get-Item -LiteralPath $OutFile).Length) bytes)"
} finally {
    if ($priConfig -and (Test-Path -LiteralPath $priConfig)) {
        Remove-Item -LiteralPath $priConfig -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $stage) {
        Remove-Item -LiteralPath $stage -Force -Recurse -ErrorAction SilentlyContinue
    }
}
