# ZIPLYN_TEST=1 bash scripts/build-windows.sh
# Runs against an isolated copy. No registry mutations, default changes or elevation.
param([Parameter(Mandatory=$true)][string]$Source)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName System.Drawing
if (!(Test-Path -LiteralPath $Source -PathType Leaf)) {throw "Missing PE: $Source"}
if (![Environment]::UserInteractive) {throw 'An interactive Windows desktop is required'}
if (Get-Process ziplyn -ErrorAction SilentlyContinue) {throw 'Close Ziplyn before single-instance tests'}
$root=Join-Path $env:LOCALAPPDATA 'Ziplyn-DevCheck'
$dir=Join-Path $root ('run-'+[guid]::NewGuid().ToString('N'))
$exe=Join-Path $dir 'ziplyn.exe'
$old=$env:APPDATA
$processes=New-Object System.Collections.ArrayList
function Start-ZiplynTest([string]$arguments){
    $opts=@{FilePath=$exe;PassThru=$true}
    if($arguments){$opts.ArgumentList=$arguments}
    $p=Start-Process @opts
    [void]$processes.Add($p)
    $timer=[Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 25
        $p.Refresh()
        if($p.HasExited -or $timer.ElapsedMilliseconds -gt 10000){throw "Window failed: $arguments"}
    } until ($p.MainWindowHandle -and $p.MainWindowTitle -match "Ziplyn")
    return $p
}
function Wait-ZiplynControl($p,$name,$timeout=10000){
    $timer=[Diagnostics.Stopwatch]::StartNew()
    $filter=New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,$name)
    do {
        $p.Refresh()
        if(!$p.MainWindowHandle){Start-Sleep -Milliseconds 10; continue}
        $window=[Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
        if(!$window){continue}
        $item=$window.FindFirst([Windows.Automation.TreeScope]::Descendants,$filter)
        if($item){return $item}
        Start-Sleep -Milliseconds 5
    } while($timer.ElapsedMilliseconds -lt $timeout -and !$p.HasExited)
    $window.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition) | ForEach-Object {Write-Host $_.Current.Name}
    throw "Missing control: $name, window $($p.MainWindowTitle) ($($p.Id))"
}
function Get-ZiplynHash($file){
    $hash=[Security.Cryptography.SHA256]::Create()
    $stream=[IO.File]::OpenRead($file)
    try {return [BitConverter]::ToString($hash.ComputeHash($stream))}
    finally {$stream.Dispose(); $hash.Dispose()}
}
function Close-ZiplynTest($p){
    [void]$p.CloseMainWindow()
    if(!$p.WaitForExit(5000) -or $p.ExitCode -ne 0){throw "Failed to exit: $($p.Id)"}
}
try {
    [void](New-Item -ItemType Directory -Path $dir -Force)
    Copy-Item -LiteralPath $Source -Destination $exe
    $env:APPDATA=$dir
    $info=(Get-Item -LiteralPath $exe).VersionInfo
    if($info.FileDescription -ne 'Ziplyn' -or $info.ProductName -ne 'Ziplyn' -or $info.OriginalFilename -ne 'ziplyn.exe'){throw 'Invalid PE metadata'}
    $icon=[Drawing.Icon]::ExtractAssociatedIcon($exe)
    if(!$icon){throw 'No associated icon'}
    $icon.Dispose()
    Write-Host "Ziplyn $($info.ProductVersion), Windows $([Environment]::OSVersion.Version)"
    $prefs=Join-Path $dir 'ziplyn\preferences.json'
    [void](New-Item -ItemType Directory -Path (Split-Path $prefs))
    '{"language":"en","appearance":"light"}' | Set-Content -LiteralPath $prefs -Encoding ASCII
    $main=Start-ZiplynTest
    foreach($i in 1..3){
        $button=(Wait-ZiplynControl $main 'Settings').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
        $timer=[Diagnostics.Stopwatch]::StartNew()
        $button.Invoke()
        [void](Wait-ZiplynControl $main 'Appearance')
        Write-Host "Settings UIA $($timer.ElapsedMilliseconds) ms"
        if($i -eq 1){
            foreach($phase in 'startup','manual'){
                $check = Wait-ZiplynControl $main 'Check for updates' 16000
                [void](Wait-ZiplynControl $main 'View GitHub releases')
                $window=[Windows.Automation.AutomationElement]::FromHandle($main.MainWindowHandle)
                $labels=$window.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition) | ForEach-Object {$_.Current.Name}
                $status=$labels | Where-Object {$_ -match '^(Up to date|Update available|No stable release|GitHub request limited|Check failed)'}
                if(!$status){throw "Missing $phase update status"}
                Write-Host "$phase update check - $status"
                if($phase -eq 'startup'){
                    $check.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
                    Start-Sleep -Milliseconds 120
                }
            }
        }
        foreach($control in 'File associations','Apply',('Windows Defaults'+[char]0x2026),'Refresh','Common','Select all','Clear'){
            [void](Wait-ZiplynControl $main $control)
        }
        (Wait-ZiplynControl $main 'Close').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        [void](Wait-ZiplynControl $main 'Browse')
    }
    $file=Join-Path $dir (([char]0x6D4B).ToString()+' & sample.bin')
    $stream=[IO.File]::Create($file)
    try {$stream.SetLength(16MB)} finally {$stream.Dispose()}
    $zip="$file.zip"
    foreach($arg in @("compress-zip ""$file""","extract-here ""$zip""")){
        $job=Start-ZiplynTest $arg
        [void](Wait-ZiplynControl $job ("Completed "+[char]183+" 100%"))
        if(!$job.Responding -or !$main.Responding){throw 'Unresponsive window'}
        Close-ZiplynTest $job
    }
    $out=Join-Path $dir (([IO.Path]::GetFileName($file))+' (2)')
    if((Get-ZiplynHash $file) -ne (Get-ZiplynHash (Join-Path $out ([IO.Path]::GetFileName($file))))){throw 'Round trip mismatch'}

    # Verify extract-to --dest extracts cleanly to the chosen target directory.
    $extractDest=Join-Path $dir 'chosen-dest'
    $extJob=Start-ZiplynTest "extract-to --dest ""$extractDest"" ""$zip"""
    [void](Wait-ZiplynControl $extJob ("Completed "+[char]183+" 100%"))
    if(!$extJob.Responding -or !$main.Responding){throw 'Unresponsive window during extract-to'}
    Close-ZiplynTest $extJob
    $extOut=Join-Path $extractDest ([IO.Path]::GetFileName($file))
    if((Get-ZiplynHash $file) -ne (Get-ZiplynHash $extOut)){throw 'Extract-to round trip mismatch'}

    # Verify compress-to hands off selected files to the running instance and opens Create mode.
    $extraFile=Join-Path $dir 'second.txt'
    'hello ziplyn' | Set-Content -LiteralPath $extraFile -Encoding ASCII
    Start-Process -FilePath $exe -ArgumentList "compress-to ""$file""" -Wait
    Start-Process -FilePath $exe -ArgumentList "compress-to ""$extraFile""" -Wait
    [void](Wait-ZiplynControl $main 'Archive Settings')
    [void](Wait-ZiplynControl $main $file)
    [void](Wait-ZiplynControl $main $extraFile)

    Close-ZiplynTest $main
    Write-Host 'PASS: PE, settings, concurrent shell jobs, extract-to, compress-to, collision, round trip and shutdown'
} finally {
    $env:APPDATA=$old
    foreach($p in $processes){
        if(!$p.HasExited){[void]$p.CloseMainWindow(); if(!$p.WaitForExit(5000)){$p.Kill();$p.WaitForExit()}}
    }
    if((Split-Path $dir) -eq $root -and (Test-Path -LiteralPath $dir)){Remove-Item -LiteralPath $dir -Force -Recurse}
}
