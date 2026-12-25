# ZIPLYN_TEST=1 bash scripts/build-windows.sh
# Runs against an isolated copy. No registry mutations, default changes or elevation.
param([Parameter(Mandatory=$true)][string]$Source)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName System.Drawing
if (!(Test-Path -LiteralPath $Source -PathType Leaf)) {throw "Missing PE: $Source"}
if (![Environment]::UserInteractive) {throw 'An interactive Windows desktop is required'}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root=Join-Path $env:LOCALAPPDATA 'Ziplyn-DevCheck'
$dir=Join-Path $root ('run-'+[guid]::NewGuid().ToString('N'))
$exe=Join-Path $dir 'ziplyn.exe'
$old=$env:APPDATA
$oldLocal=$env:LOCALAPPDATA
$oldUser=$env:USERNAME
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
function Assert-ZiplynContents($path,$expected){
    $archive=[IO.Compression.ZipFile]::OpenRead($path)
    try {
        $files=@($archive.Entries | Where-Object {$_.Name})
        if($files.Count -ne $expected.Count){throw "Wrong entry count in $path"}
        foreach($entry in $expected.GetEnumerator()){
            $item=$archive.GetEntry($entry.Key)
            if(!$item){throw "Missing $($entry.Key) in $path"}
            $stream=$item.Open()
            $hash=[Security.Cryptography.SHA256]::Create()
            try {$actual=[BitConverter]::ToString($hash.ComputeHash($stream))}
            finally {$stream.Dispose(); $hash.Dispose()}
            if($actual -ne (Get-ZiplynHash $entry.Value)){throw "Wrong payload in $path"}
        }
    } finally {$archive.Dispose()}
}
function Close-ZiplynTest($p){
    [void]$p.CloseMainWindow()
    if(!$p.WaitForExit(5000) -or $p.ExitCode -ne 0){throw "Failed to exit: $($p.Id)"}
}
try {
    [void](New-Item -ItemType Directory -Path $dir -Force)
    Copy-Item -LiteralPath $Source -Destination $exe
    # cpui-desktop 0.4 uses USERNAME + app ID for the Windows pipe.
    # Keep our launches in a dedicated scope, including the handoff check.
    $env:USERNAME='ziplyn-e2e-'+[guid]::NewGuid().ToString('N')
    $env:LOCALAPPDATA=$dir
    $env:APPDATA=$dir
    $info=(Get-Item -LiteralPath $exe).VersionInfo
    if($info.FileDescription -ne 'Ziplyn' -or $info.ProductName -ne 'Ziplyn' -or $info.OriginalFilename -ne 'ziplyn.exe'){throw 'Invalid PE metadata'}
    $icon=[Drawing.Icon]::ExtractAssociatedIcon($exe)
    if(!$icon){throw 'No associated icon'}
    $icon.Dispose()
    Write-Host "Ziplyn $($info.ProductVersion), Windows $([Environment]::OSVersion.Version)"
    $prefs=Join-Path $dir 'ziplyn\preferences.json'
    [void](New-Item -ItemType Directory -Path (Split-Path $prefs))
    '{"language":"en","appearance":"light","settings":{"open_after_extract":false,"auto_close_progress":false}}' | Set-Content -LiteralPath $prefs -Encoding ASCII
    $main=Start-ZiplynTest
    foreach($i in 1..3){
        $button=(Wait-ZiplynControl $main 'Settings').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
        $timer=[Diagnostics.Stopwatch]::StartNew()
        $button.Invoke()
        (Wait-ZiplynControl $main 'General').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        [void](Wait-ZiplynControl $main 'Appearance')
        [void](Wait-ZiplynControl $main 'Interface density')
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
        (Wait-ZiplynControl $main 'Extraction').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        [void](Wait-ZiplynControl $main 'Smart extract on double-click')
        [void](Wait-ZiplynControl $main 'Open folder after extraction')
        (Wait-ZiplynControl $main 'Progress').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        [void](Wait-ZiplynControl $main 'Close progress window on success')
        (Wait-ZiplynControl $main 'File associations').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        foreach($control in 'Apply',('Windows Defaults'+[char]0x2026),'Refresh','Common','Select all','Clear'){
            [void](Wait-ZiplynControl $main $control)
        }
        (Wait-ZiplynControl $main 'Close').GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        [void](Wait-ZiplynControl $main 'Browse')
    }
    Close-ZiplynTest $main

    $prefix=([char]0x6D4B).ToString()+' & sample'
    $file=Join-Path $dir "$prefix.bin"
    $stream=[IO.File]::Create($file)
    try {$stream.SetLength(16MB); $stream.WriteByte(97)} finally {$stream.Dispose()}
    $zip=Join-Path $dir "$prefix.zip"
    $job=Start-ZiplynTest "compress-zip ""$file"""
    [void](Wait-ZiplynControl $job '1 created, 0 skipped, 0 failed')
    Close-ZiplynTest $job
    if(!(Test-Path -LiteralPath $zip -PathType Leaf) -or (Test-Path -LiteralPath "$file.zip")){throw 'Incorrect ZIP stem'}
    $main=Start-ZiplynTest
    $done="Completed "+[char]183+" 100%"
    $job=Start-ZiplynTest "extract-here ""$zip"""
    [void](Wait-ZiplynControl $job $done)
    if(!$job.Responding -or !$main.Responding){throw 'Unresponsive window'}
    Close-ZiplynTest $job
    $out=Join-Path $dir "$prefix (2).bin"
    if((Get-ZiplynHash $file) -ne (Get-ZiplynHash $out)){throw 'Smart file collision mismatch'}
    $extractDest=Join-Path $dir 'chosen-dest'
    $extJob=Start-ZiplynTest "extract-to --dest ""$extractDest"" ""$zip"""
    [void](Wait-ZiplynControl $extJob $done)
    if(!$extJob.Responding -or !$main.Responding){throw 'Unresponsive window during extract-to'}
    Close-ZiplynTest $extJob
    $extOut=Join-Path $extractDest ([IO.Path]::GetFileName($file))
    if((Get-ZiplynHash $file) -ne (Get-ZiplynHash $extOut)){throw 'Extract-to round trip mismatch'}
    Write-Host 'PASS: smart single-file collision, concurrent extract-to and round trip'

    # One launch carries both items. Search only this process's windows for the forwarded selection.
    $extraFile=Join-Path $dir 'second.txt'
    'hello ziplyn' | Set-Content -LiteralPath $extraFile -Encoding ASCII
    $forward=Start-Process -FilePath $exe -ArgumentList "compress-to ""$file"" ""$extraFile""" -PassThru
    [void]$processes.Add($forward)
    if(!$forward.WaitForExit(10000) -or $forward.ExitCode -ne 0){throw 'Forwarding failed'}
    $filter=New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ProcessIdProperty,$main.Id)
    $desktop=[Windows.Automation.AutomationElement]::RootElement
    $timer=[Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 50
        $create=@($desktop.FindAll([Windows.Automation.TreeScope]::Children,$filter) | Where-Object {
            $labels=$_.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition) | ForEach-Object {$_.Current.Name}
            ($labels -contains 'Archive Settings') -and ($labels -contains $file) -and ($labels -contains $extraFile)
        })
    } until ($create.Count -or $timer.ElapsedMilliseconds -gt 10000)
    if($create.Count -ne 1){throw 'Expected one forwarded Create window with both inputs'}
    $create[0].GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Close()
    [void](Wait-ZiplynControl $main 'Browse')
    Close-ZiplynTest $main
    Write-Host 'PASS: compress-to multi-select handoff'

    # Compare exact file lists and payload hashes using an independent ZIP reader.
    $a=Join-Path $dir "$prefix A"
    $b=Join-Path $dir "$prefix B"
    [void](New-Item -ItemType Directory -Path $a,$b)
    $left=Join-Path $a 'left.txt'
    $right=Join-Path $b 'right.txt'
    [IO.File]::WriteAllText($left,'left contents')
    [IO.File]::WriteAllText($right,'right contents')
    $both=@{"$prefix A/left.txt"=$left; "$prefix B/right.txt"=$right}
    $job=Start-ZiplynTest "compress-zip ""$a"" ""$b"""
    [void](Wait-ZiplynControl $job '1 created, 0 skipped, 0 failed')
    Close-ZiplynTest $job
    $merged=Join-Path $dir "$(Split-Path -Leaf $dir).zip"
    Assert-ZiplynContents $merged $both
    $job=Start-ZiplynTest "compress-separate-zip ""$a"" ""$b"""
    [void](Wait-ZiplynControl $job '2 created, 0 skipped, 0 failed')
    Close-ZiplynTest $job
    Assert-ZiplynContents "$a.zip" @{"$prefix A/left.txt"=$left}
    Assert-ZiplynContents "$b.zip" @{"$prefix B/right.txt"=$right}
    Write-Host 'PASS: merged and separate ZIP names, entries and hashes'

    # One selection disappears before the worker starts. Merging must fail,
    # while separate compression still publishes its remaining job.
    $partial=Join-Path $dir 'missing selection'
    [void](New-Item -ItemType Directory -Path $partial)
    $valid=Join-Path $partial "$prefix ok.txt"
    $missing=Join-Path $partial "$prefix gone.txt"
    [IO.File]::WriteAllText($valid,'surviving item')
    $job=Start-ZiplynTest "compress-zip ""$missing"" ""$valid"""
    [void](Wait-ZiplynControl $job '0 created, 0 skipped, 1 failed')
    Close-ZiplynTest $job
    if(@(Get-ChildItem -LiteralPath $partial -Filter '*.zip').Count){throw 'Incomplete merged ZIP was published'}
    $job=Start-ZiplynTest "compress-separate-zip ""$missing"" ""$valid"""
    [void](Wait-ZiplynControl $job '1 created, 0 skipped, 1 failed')
    Close-ZiplynTest $job
    if(@(Get-ChildItem -LiteralPath $partial -Filter '*.zip').Count -ne 1){throw 'Incorrect separate ZIP count after a failure'}
    Assert-ZiplynContents (Join-Path $partial "$prefix ok.zip") @{"$prefix ok.txt"=$valid}
    Write-Host 'PASS: missing selection reported and no incomplete merged output'

    foreach($action in 'extract-here','extract-direct','extract-folder'){
        $target=Join-Path $dir $action
        [void](New-Item -ItemType Directory -Path $target)
        $inputZip=Join-Path $target "$prefix test.zip"
        Copy-Item -LiteralPath $merged -Destination $inputZip
        $job=Start-ZiplynTest "$action ""$inputZip"""
        [void](Wait-ZiplynControl $job $done)
        Close-ZiplynTest $job
        $base=if($action -eq 'extract-direct'){$target}else{Join-Path $target "$prefix test"}
        $files=@(Get-ChildItem -LiteralPath $target -Recurse -File | Where-Object {$_.FullName -ne $inputZip})
        if($files.Count -ne 2){throw "$action unexpected file count"}
        foreach($item in $both.GetEnumerator()){
            if((Get-ZiplynHash $item.Value) -ne (Get-ZiplynHash (Join-Path $base $item.Key))){throw "$action layout or payload mismatch"}
        }
        Write-Host "PASS: $action layout and hashes"
    }

    # Verify auto_close_progress = true exits lightweight Quick compress windows automatically.
    '{"language":"en","appearance":"light","settings":{"open_after_extract":false,"auto_close_progress":true}}' | Set-Content -LiteralPath $prefs -Encoding ASCII
    $autoDir=Join-Path $dir 'auto-close'
    [void](New-Item -ItemType Directory -Path $autoDir)
    $autoA=Join-Path $autoDir 'a.txt'
    $autoB=Join-Path $autoDir 'b.txt'
    [IO.File]::WriteAllText($autoA,'auto-a')
    [IO.File]::WriteAllText($autoB,'auto-b')
    foreach($args in @("compress-zip ""$autoA""", "compress-separate-zip ""$autoA"" ""$autoB""")){
        $p=Start-Process -FilePath $exe -ArgumentList $args -PassThru
        [void]$processes.Add($p)
        if(!$p.WaitForExit(10000) -or $p.ExitCode -ne 0){
            throw "Expected auto-close exit for: $args"
        }
    }
    if(!(Test-Path -LiteralPath (Join-Path $autoDir 'a.zip')) -or !(Test-Path -LiteralPath (Join-Path $autoDir 'b.zip'))){
        throw 'Auto-close compression did not produce expected archives'
    }
    Write-Host 'PASS: compress auto_close_progress exits cleanly'

    Write-Host 'PASS: PE, settings, compression, extraction, handoff and shutdown'
} finally {
    $env:APPDATA=$old
    $env:LOCALAPPDATA=$oldLocal
    $env:USERNAME=$oldUser
    foreach($p in $processes){
        if(!$p.HasExited){[void]$p.CloseMainWindow(); if(!$p.WaitForExit(5000)){$p.Kill();$p.WaitForExit()}}
    }
    if((Split-Path $dir) -eq $root -and (Test-Path -LiteralPath $dir)){Remove-Item -LiteralPath $dir -Force -Recurse}
}
