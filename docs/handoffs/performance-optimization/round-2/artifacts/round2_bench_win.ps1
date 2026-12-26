$ErrorActionPreference = "Stop"

$Work = Join-Path $env:LOCALAPPDATA "Ziplyn-DevCheck"
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path (Join-Path $Work "bin") | Out-Null
New-Item -ItemType Directory -Path (Join-Path $Work "fixtures") | Out-Null

$AuditDir = "C:\Users\AstralYang\AppData\Local\Temp\Ziplyn-audit-0924e86-4l88ut"
$R2Built = "\\wsl.localhost\Debian\home\astral\.cache\ziplyn-target\x86_64-pc-windows-gnu\release\ziplark.exe"
$IndWsl = "\\wsl.localhost\Debian\home\astral\.cache\ziplyn-independent-0924e86-4l88ut"

Copy-Item (Join-Path $AuditDir "base.exe") (Join-Path $Work "bin\base.exe")
Copy-Item (Join-Path $AuditDir "candidate.exe") (Join-Path $Work "bin\round1.exe")
Copy-Item $R2Built (Join-Path $Work "bin\round2.exe")

# Copy fixtures to native NTFS so measurements exclude 9P overhead
Copy-Item (Join-Path $AuditDir "large.zip") (Join-Path $Work "fixtures\large.zip")
Copy-Item (Join-Path $AuditDir "small.zip") (Join-Path $Work "fixtures\small.zip")
Copy-Item (Join-Path $IndWsl "a.med.tar.gz") (Join-Path $Work "fixtures\a.med.tar.gz")
Copy-Item (Join-Path $IndWsl "b.med.tar.gz") (Join-Path $Work "fixtures\b.med.tar.gz")
Copy-Item (Join-Path $IndWsl "a.big.tar.gz") (Join-Path $Work "fixtures\a.big.tar.gz")
Copy-Item (Join-Path $IndWsl "b.big.tar.gz") (Join-Path $Work "fixtures\b.big.tar.gz")
Copy-Item -Recurse (Join-Path $IndWsl "corners") (Join-Path $Work "fixtures\corners")

$Bins = @{
    base   = (Join-Path $Work "bin\base.exe")
    round1 = (Join-Path $Work "bin\round1.exe")
    round2 = (Join-Path $Work "bin\round2.exe")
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
$Corners = Join-Path $Fx "corners"

Write-Host "=== WINDOWS NATIVE CORNERS ==="
$CornerCases = @(
    @{ name = "diff_a_b_tar"; args = @("diff", "a.tar", "b.tar", "--unified") },
    @{ name = "diff_left_right_zip"; args = @("diff", "left.zip", "right.zip", "--unified", "--json") },
    @{ name = "cat_alt_zip"; args = @("cat", "alt.zip", "doc.txt") },
    @{ name = "hash_empty_no_pw"; args = @("hash", "empty.zip") },
    @{ name = "hash_empty_wrong_pw"; args = @("hash", "empty.zip", "-p", "wrong") },
    @{ name = "hash_empty_right_pw"; args = @("hash", "empty.zip", "-p", "SampleForAudit") },
    @{ name = "test_empty_no_pw"; args = @("test", "empty.zip") }
)
$CornerOut = [ordered]@{}
foreach ($cc in $CornerCases) {
    $entry = [ordered]@{}
    foreach ($v in @("base", "round1", "round2")) {
        $r = Invoke-One $v $cc.args $Corners
        $entry[$v] = [ordered]@{ rc = $r.rc; stdout = $r.stdout; stderr = $r.stderr }
    }
    $same = ($entry.base.rc -eq $entry.round2.rc) -and ($entry.base.stdout -eq $entry.round2.stdout) -and ($entry.base.stderr -eq $entry.round2.stderr)
    Write-Host ("CORNER {0,-22} round2==base? {1}" -f $cc.name, $same)
    if (-not $same) {
        Write-Host "  BASE:   rc=$($entry.base.rc) out=$($entry.base.stdout) err=$($entry.base.stderr)"
        Write-Host "  ROUND2: rc=$($entry.round2.rc) out=$($entry.round2.stdout) err=$($entry.round2.stderr)"
    }
    $CornerOut[$cc.name] = $entry
}

Write-Host "=== WINDOWS NATIVE THREE-WAY BENCHMARKS ==="
$Cases = @(
    @{ name = "test_large_zip"; args = @("test", (Join-Path $Fx "large.zip")); rounds = 5 },
    @{ name = "hash_large_zip"; args = @("hash", (Join-Path $Fx "large.zip")); rounds = 5 },
    @{ name = "test_small_zip"; args = @("test", (Join-Path $Fx "small.zip")); rounds = 5 },
    @{ name = "hash_small_zip"; args = @("hash", (Join-Path $Fx "small.zip")); rounds = 5 },
    @{ name = "info_small_zip"; args = @("info", (Join-Path $Fx "small.zip")); rounds = 5 },
    @{ name = "med_plain_gz"; args = @("diff", (Join-Path $Fx "a.med.tar.gz"), (Join-Path $Fx "b.med.tar.gz")); rounds = 3; vers = @("base", "round1", "round2") },
    @{ name = "med_unified_gz"; args = @("diff", (Join-Path $Fx "a.med.tar.gz"), (Join-Path $Fx "b.med.tar.gz"), "--unified"); rounds = 3; vers = @("base", "round1", "round2") },
    @{ name = "reversed_big_gz"; args = @("diff", (Join-Path $Fx "a.big.tar.gz"), (Join-Path $Fx "b.big.tar.gz"), "--unified"); rounds = 3; vers = @("round1", "round2") }
)

function Get-Median([double[]]$Vals) {
    $s = $Vals | Sort-Object
    $n = $s.Count
    if ($n % 2 -eq 1) { return [math]::Round($s[[int]($n / 2)], 2) }
    return [math]::Round(($s[$n / 2 - 1] + $s[$n / 2]) / 2.0, 2)
}

$BenchOut = [ordered]@{}
$Versions = @("base", "round1", "round2")
foreach ($c in $Cases) {
    $caseVers = if ($c.ContainsKey("vers")) { $c.vers } else { $Versions }
    $samples = [ordered]@{}
    foreach ($v in $caseVers) { $samples[$v] = @() }
    for ($r = 0; $r -le $c.rounds; $r++) {
        $n = $caseVers.Count
        $k = $r % $n
        $order = @($caseVers[$k..($n - 1)])
        if ($k -gt 0) { $order += @($caseVers[0..($k - 1)]) }
        foreach ($v in $order) {
            $res = Invoke-One $v $c.args $Work
            if ($res.rc -ne 0) { throw "$v failed ($($res.rc)) on $($c.name): $($res.stderr)" }
            if ($r -gt 0) {
                $samples[$v] += [ordered]@{
                    wall_ms  = $res.wall_ms
                    cpu_ms   = $res.cpu_ms
                    peak_mib = $res.peak_mib
                    sha16    = $res.sha16
                }
            }
        }
    }
    $summary = [ordered]@{}
    $digests = [ordered]@{}
    foreach ($v in $caseVers) {
        $xs = $samples[$v]
        $walls = $xs | ForEach-Object { [double]$_.wall_ms }
        $cpus = $xs | ForEach-Object { [double]$_.cpu_ms }
        $peaks = $xs | ForEach-Object { [double]$_.peak_mib }
        $summary[$v] = [ordered]@{
            wall_ms = Get-Median $walls
            min_wall = [math]::Round(($walls | Measure-Object -Minimum).Minimum, 2)
            max_wall = [math]::Round(($walls | Measure-Object -Maximum).Maximum, 2)
            cpu_ms  = Get-Median $cpus
            peak_mib = Get-Median $peaks
        }
        $digests[$v] = @($xs | ForEach-Object { $_.sha16 } | Select-Object -Unique)
    }
    $refV = if ($caseVers -contains "base") { "base" } else { "round1" }
    $match = (($digests[$refV] -join ",") -eq ($digests.round2 -join ","))
    Write-Host ("== {0} (round2=={1}: {2}) ==" -f $c.name, $refV, $match)
    foreach ($v in $caseVers) {
        $s = $summary[$v]
        Write-Host ("  {0,-6}: wall={1,8:F2} ms [{2:F2}..{3:F2}] cpu={4,8:F2} peak={5,6:F2} MiB sha={6}" -f $v, $s.wall_ms, $s.min_wall, $s.max_wall, $s.cpu_ms, $s.peak_mib, ($digests[$v] -join ","))
    }
    $BenchOut[$c.name] = [ordered]@{ summary = $summary; digests = $digests; match_ref = $refV; match = $match; samples = $samples }
}

$Sizes = [ordered]@{}
foreach ($v in $Versions) {
    $Sizes[$v] = (Get-Item $Bins[$v]).Length
}

$OutPath = "C:\Users\AstralYang\.gemini\antigravity\brain\f136519f-834e-458d-b244-bfe58e0471ec\scratch\round2_win_threeway.json"
$Full = [ordered]@{ sizes = $Sizes; corners = $CornerOut; benchmarks = $BenchOut }
$Full | ConvertTo-Json -Depth 8 | Set-Content -Path $OutPath -Encoding UTF8
Write-Host "Saved -> $OutPath"

Remove-Item -Recurse -Force $Work
Write-Host "WIN_BENCH_DONE"
