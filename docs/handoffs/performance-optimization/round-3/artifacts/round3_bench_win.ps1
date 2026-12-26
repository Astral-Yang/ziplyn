$ErrorActionPreference = "Stop"

$Work = Join-Path $env:LOCALAPPDATA "Ziplyn-DevCheck-R3"
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path (Join-Path $Work "bin") | Out-Null
New-Item -ItemType Directory -Path (Join-Path $Work "fixtures") | Out-Null

$AuditDir = "C:\Users\AstralYang\AppData\Local\Temp\Ziplyn-audit-0924e86-4l88ut"
$Audit2Wsl = "\\wsl.localhost\Debian\home\astral\.cache\ziplyn-audit2-4l88ut"
$IndWsl = "\\wsl.localhost\Debian\home\astral\.cache\ziplyn-independent-0924e86-4l88ut"
$R3Built = "\\wsl.localhost\Debian\home\astral\.cache\ziplyn-target\x86_64-pc-windows-gnu\release\ziplark.exe"

Copy-Item (Join-Path $AuditDir "base.exe") (Join-Path $Work "bin\old.exe")
Copy-Item (Join-Path $AuditDir "candidate.exe") (Join-Path $Work "bin\new.exe")
Copy-Item (Join-Path $Audit2Wsl "r2\ziplark.exe") (Join-Path $Work "bin\r2.exe")
Copy-Item $R3Built (Join-Path $Work "bin\r3.exe")

# Copy fixtures to native NTFS so measurements exclude 9P overhead
foreach ($f in @("large.zip", "small.zip")) {
    Copy-Item (Join-Path $AuditDir $f) (Join-Path $Work "fixtures\$f")
}
foreach ($f in @("a.med.tar.gz","b.med.tar.gz","a.big.tar.gz","b.big.tar.gz")) {
    Copy-Item (Join-Path $IndWsl $f) (Join-Path $Work "fixtures\$f")
}
foreach ($f in @("L.tar","R.tar","L.tar.gz","R.tar.gz","L.zip","R.zip","Lfile.tar","d0.zip","d1.zip","d2.zip","d3.zip","secure.7z","mid.zip","mid32.zip")) {
    Copy-Item (Join-Path $Audit2Wsl $f) (Join-Path $Work "fixtures\$f")
}
Copy-Item -Recurse (Join-Path $IndWsl "corners") (Join-Path $Work "fixtures\corners")

$Bins = [ordered]@{
    old = (Join-Path $Work "bin\old.exe")
    new = (Join-Path $Work "bin\new.exe")
    r2  = (Join-Path $Work "bin\r2.exe")
    r3  = (Join-Path $Work "bin\r3.exe")
}

function Invoke-One([string]$Ver, [string[]]$CmdArgs, [string]$WorkDir) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Bins[$Ver]
    foreach ($a in $CmdArgs) {
        if ($a -match '\s') { $psi.Arguments += " `"$a`"" } else { $psi.Arguments += " $a" }
    }
    $psi.Arguments = $psi.Arguments.TrimStart()
    $psi.WorkingDirectory = $WorkDir
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true

    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    [void]$proc.Start()
    $ms = New-Object System.IO.MemoryStream
    $outTask = $proc.StandardOutput.BaseStream.CopyToAsync($ms)
    $errTask = $proc.StandardError.ReadToEndAsync()
    $peakWs = [int64]0
    while (-not $proc.HasExited) {
        try {
            $proc.Refresh()
            if ($proc.PeakWorkingSet64 -gt $peakWs) { $peakWs = $proc.PeakWorkingSet64 }
        } catch {}
        Start-Sleep -Milliseconds 2
    }
    try {
        $proc.Refresh()
        if ($proc.PeakWorkingSet64 -gt $peakWs) { $peakWs = $proc.PeakWorkingSet64 }
    } catch {}
    $outTask.Wait()
    $errText = $errTask.Result
    $sw.Stop()
    $cpuMs = $proc.TotalProcessorTime.TotalMilliseconds
    $rc = $proc.ExitCode
    $proc.Dispose()

    $sha = [System.Security.Cryptography.SHA256]::Create()
    $bytes = $ms.ToArray()
    $hashBytes = $sha.ComputeHash($bytes)
    $sha.Dispose()
    $ms.Dispose()
    $hex = ($hashBytes | ForEach-Object { $_.ToString("x2") }) -join ""
    return [ordered]@{
        rc       = $rc
        wall_ms  = [math]::Round($sw.Elapsed.TotalMilliseconds, 2)
        cpu_ms   = [math]::Round($cpuMs, 2)
        peak_mib = [math]::Round($peakWs / 1MB, 2)
        sha16    = $hex.Substring(0, 16)
        stdout   = [System.Text.Encoding]::UTF8.GetString($bytes).Trim()
        stderr   = $errText.Trim()
    }
}

$Fx = Join-Path $Work "fixtures"
$EdgeCases = @(
    @{ name = "cat_d0"; args = @("cat", "d0.zip", "doc.txt") },
    @{ name = "cat_d1"; args = @("cat", "d1.zip", "a/b.txt") },
    @{ name = "cat_d2"; args = @("cat", "d2.zip", "a/b/c.txt") },
    @{ name = "cat_d3"; args = @("cat", "d3.zip", "doc.txt") },
    @{ name = "cat_alt"; args = @("cat", "corners/alt.zip", "doc.txt") },
    @{ name = "diff_L_R_tar"; args = @("diff", "L.tar", "R.tar", "--unified") },
    @{ name = "diff_L_R_tgz"; args = @("diff", "L.tar.gz", "R.tar.gz", "--unified") },
    @{ name = "diff_Lzip_Lfiletar"; args = @("diff", "L.zip", "Lfile.tar", "--unified") },
    @{ name = "diff_Lzip_Rzip"; args = @("diff", "L.zip", "R.zip", "--unified") },
    @{ name = "diff_a_b_tar"; args = @("diff", "corners/a.tar", "corners/b.tar", "--unified") },
    @{ name = "diff_left_right_zip"; args = @("diff", "corners/left.zip", "corners/right.zip", "--unified", "--json") },
    @{ name = "hash_empty_no_pw"; args = @("hash", "corners/empty.zip") },
    @{ name = "hash_empty_wrong_pw"; args = @("hash", "corners/empty.zip", "-p", "wrong") },
    @{ name = "hash_empty_right_pw"; args = @("hash", "corners/empty.zip", "-p", "SampleForAudit") },
    @{ name = "hash_7z_no_pw"; args = @("hash", "secure.7z") },
    @{ name = "hash_7z_wrong_pw"; args = @("hash", "secure.7z", "-p", "wrong") },
    @{ name = "hash_7z_right_pw"; args = @("hash", "secure.7z", "-p", "SampleForAudit") },
    @{ name = "test_empty_no_pw"; args = @("test", "corners/empty.zip") }
)

Write-Host "=== WINDOWS NATIVE EDGES (4-WAY) ==="
$EdgeOut = [ordered]@{}
foreach ($cc in $EdgeCases) {
    $entry = [ordered]@{}
    foreach ($v in @("old", "new", "r2", "r3")) {
        $r = Invoke-One $v $cc.args $Fx
        $entry[$v] = [ordered]@{ rc = $r.rc; stdout = $r.stdout; stderr = $r.stderr }
    }
    $r3e = $entry.r3
    Write-Host ("EDGE {0,-22} rc={1} out={2} err={3}" -f $cc.name, $r3e.rc, ($r3e.stdout -replace "`r?`n"," | "), $r3e.stderr)
    $EdgeOut[$cc.name] = $entry
}

function Get-Median([double[]]$Vals) {
    $s = $Vals | Sort-Object
    $n = $s.Count
    if ($n % 2 -eq 1) { return [math]::Round($s[[int]($n / 2)], 2) }
    return [math]::Round(($s[$n / 2 - 1] + $s[$n / 2]) / 2.0, 2)
}

Write-Host "=== WINDOWS NATIVE 4-WAY BENCHMARKS ==="
$All4 = @("old", "new", "r2", "r3")
$Cases = @(
    @{ name = "8test"; args = @("test", (Join-Path $Fx "large.zip")); rounds = 5; vers = $All4 },
    @{ name = "8hash"; args = @("hash", (Join-Path $Fx "large.zip")); rounds = 5; vers = $All4 },
    @{ name = "8mid"; args = @("hash", (Join-Path $Fx "mid.zip")); rounds = 5; vers = $All4 },
    @{ name = "32mid"; args = @("hash", (Join-Path $Fx "mid32.zip")); rounds = 5; vers = $All4 },
    @{ name = "test100k"; args = @("test", (Join-Path $Fx "small.zip")); rounds = 5; vers = $All4 },
    @{ name = "hash100k"; args = @("hash", (Join-Path $Fx "small.zip")); rounds = 5; vers = $All4 },
    @{ name = "info100k"; args = @("info", (Join-Path $Fx "small.zip")); rounds = 5; vers = $All4 },
    @{ name = "medplain"; args = @("diff", (Join-Path $Fx "a.med.tar.gz"), (Join-Path $Fx "b.med.tar.gz")); rounds = 3; vers = $All4 },
    @{ name = "medpatch"; args = @("diff", (Join-Path $Fx "a.med.tar.gz"), (Join-Path $Fx "b.med.tar.gz"), "--unified"); rounds = 3; vers = $All4 },
    @{ name = "reverse"; args = @("diff", (Join-Path $Fx "a.big.tar.gz"), (Join-Path $Fx "b.big.tar.gz"), "--unified"); rounds = 3; vers = @("new", "r2", "r3") }
)

$BenchOut = [ordered]@{}
foreach ($c in $Cases) {
    $vers = $c.vers
    $samples = [ordered]@{}
    foreach ($v in $vers) { $samples[$v] = @() }
    for ($r = 0; $r -le $c.rounds; $r++) {
        $n = $vers.Count
        $k = $r % $n
        $order = @($vers[$k..($n - 1)])
        if ($k -gt 0) { $order += @($vers[0..($k - 1)]) }
        foreach ($v in $order) {
            $res = Invoke-One $v $c.args $Work
            if ($res.rc -ne 0) { throw "$v failed ($($res.rc)) on $($c.name): $($res.stderr)" }
            if ($r -gt 0) {
                $samples[$v] += [ordered]@{ wall_ms = $res.wall_ms; cpu_ms = $res.cpu_ms; peak_mib = $res.peak_mib; sha16 = $res.sha16 }
            }
        }
    }
    $summary = [ordered]@{}
    $digests = [ordered]@{}
    foreach ($v in $vers) {
        $xs = $samples[$v]
        $walls = $xs | ForEach-Object { [double]$_.wall_ms }
        $cpus = $xs | ForEach-Object { [double]$_.cpu_ms }
        $peaks = $xs | ForEach-Object { [double]$_.peak_mib }
        $summary[$v] = [ordered]@{
            wall_ms  = Get-Median $walls
            min_wall = [math]::Round(($walls | Measure-Object -Minimum).Minimum, 2)
            max_wall = [math]::Round(($walls | Measure-Object -Maximum).Maximum, 2)
            cpu_ms   = Get-Median $cpus
            peak_mib = Get-Median $peaks
        }
        $digests[$v] = @($xs | ForEach-Object { $_.sha16 } | Select-Object -Unique)
    }
    $refV = if ($vers -contains "old") { "old" } else { "r2" }
    $match = (($digests[$refV] -join ",") -eq ($digests.r3 -join ","))
    Write-Host ("== {0} (r3=={1}: {2}) ==" -f $c.name, $refV, $match)
    foreach ($v in $vers) {
        $s = $summary[$v]
        Write-Host ("  {0,-4}: wall={1,8:F2} ms [{2:F2}..{3:F2}] cpu={4,8:F2} peak={5,6:F2} MiB sha={6}" -f $v, $s.wall_ms, $s.min_wall, $s.max_wall, $s.cpu_ms, $s.peak_mib, ($digests[$v] -join ","))
    }
    $BenchOut[$c.name] = [ordered]@{ summary = $summary; digests = $digests; match_ref = $refV; match = $match; samples = $samples }
}

$Sizes = [ordered]@{}
foreach ($v in $All4) { $Sizes[$v] = (Get-Item $Bins[$v]).Length }

$OutPath = "C:\Users\AstralYang\.gemini\antigravity\brain\f136519f-834e-458d-b244-bfe58e0471ec\scratch\round3_win_fourway.json"
[ordered]@{ sizes = $Sizes; edges = $EdgeOut; benchmarks = $BenchOut } | ConvertTo-Json -Depth 8 | Set-Content -Path $OutPath -Encoding UTF8
Write-Host "Saved -> $OutPath"
Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue
Write-Host "R3_WIN_BENCH_DONE"
