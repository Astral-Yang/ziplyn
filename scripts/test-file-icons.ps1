param([Parameter(Mandatory=$true)][string]$Source)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class ZiplynIcons {
 [DllImport("shell32.dll", CharSet=CharSet.Unicode)]
 public static extern uint ExtractIconEx(string file, int id, out IntPtr large, out IntPtr small, uint count);
 [DllImport("user32.dll")]
 public static extern bool DestroyIcon(IntPtr icon);
}
"@
$dir=Join-Path $env:LOCALAPPDATA 'Ziplyn-DevCheck'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$exe=Join-Path $dir ("icons-"+[guid]::NewGuid()+".exe")
Copy-Item -LiteralPath $Source -Destination $exe
try {
    $hashes=@{}
    foreach($id in 101..132) {
        $large=$small=[IntPtr]::Zero
        try {
            $null=[ZiplynIcons]::ExtractIconEx($exe,-$id,[ref]$large,[ref]$small,1)
            if($large -eq [IntPtr]::Zero -or $small -eq [IntPtr]::Zero){throw "Missing icon $id"}
            $bitmap=[Drawing.Icon]::FromHandle($large).ToBitmap()
            $stream=New-Object IO.MemoryStream
            $bitmap.Save($stream,[Drawing.Imaging.ImageFormat]::Png)
            $hashes[[Convert]::ToBase64String($stream.ToArray())]=$id
            $stream.Dispose()
            $bitmap.Dispose()
        } finally {
            foreach($handle in $large,$small){if($handle -ne [IntPtr]::Zero){[void][ZiplynIcons]::DestroyIcon($handle)}}
        }
    }
    if($hashes.Count -ne 32){throw "Only $($hashes.Count) distinct icons"}
    Write-Output '32 distinct Explorer icons extracted'
} finally { Remove-Item -LiteralPath $exe }
