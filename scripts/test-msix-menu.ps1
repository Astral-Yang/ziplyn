# Windows PowerShell, Developer Mode. Use a local Release BinDir and the Windows
# ui_smoke test executable from cargo test --no-run --test ui_smoke.
param(
    [Parameter(Mandatory)][string]$BinDir,
    [Parameter(Mandatory)][string]$UiTest
)
$ErrorActionPreference='Stop'
$identity='AstralLab.Ziplyn.MenuCheck'
if(Get-AppxPackage $identity){ throw 'Test package already registered' }
if(Test-Path 'Registry::HKEY_CLASSES_ROOT\CLSID\{E8A31B20-4C6F-4F92-9A51-7C1D8E30B406}'){
    throw 'Store menu already registered. Use a clean test machine.'
}
$root=Join-Path $env:LOCALAPPDATA 'Ziplyn-DevCheck'
$d=Join-Path $root ('menu-'+[guid]::NewGuid().ToString('N'))
$test=(Resolve-Path -LiteralPath $UiTest).Path
$msix=Join-Path $PSScriptRoot '..\packaging\windows\msix'
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class MenuCheck {
 [ComImport,Guid("A08CE4D0-FA25-44AB-B57C-C7B1C323E0B9"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
 interface ICommand {
   void Title(); void Icon(); void Tip(); void Id();
   void GetState(IntPtr selection,int slow,out uint state);
 }
 [DllImport("shell32.dll", CharSet=CharSet.Unicode,PreserveSig=false)]
 static extern void SHCreateItemFromParsingName(string name,IntPtr ctx,ref Guid iid,out IntPtr item);
 [DllImport("shell32.dll",PreserveSig=false)]
 static extern void SHCreateShellItemArrayFromShellItem(IntPtr item,ref Guid iid,out IntPtr array);
 public static uint State(string path){
   Guid itemid=new Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE");
   Guid arrid=new Guid("B63EA76D-1F85-456F-A19C-48159EFA858B");
   var root=(ICommand)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("E8A31B20-4C6F-4F92-9A51-7C1D8E30B406")));
   IntPtr item,arr; uint state;
   SHCreateItemFromParsingName(path,IntPtr.Zero,ref itemid,out item);
   SHCreateShellItemArrayFromShellItem(item,ref arrid,out arr);
   try {root.GetState(arr,0,out state); return state;}
   finally {Marshal.Release(arr); Marshal.Release(item); Marshal.ReleaseComObject(root);}
 }
}
"@
try {
    New-Item -ItemType Directory -Force $d | Out-Null
    Copy-Item "$BinDir\ziplyn.exe","$BinDir\ziplyn_shell_ext.dll" -Destination $d
    Copy-Item "$msix\Assets" -Destination $d -Recurse
    # Leave the association placeholder empty, so no archive handlers change.
    $xml=[xml]((Get-Content "$msix\AppxManifest.store.xml" -Raw).Replace('__VERSION__','1.0.5').Replace('__ARCH__','x64'))
    $xml.Package.Identity.Name=$identity
    $xml.Save("$d\AppxManifest.xml")
    Add-AppxPackage -Register "$d\AppxManifest.xml"
    $family=(Get-AppxPackage $identity).PackageFamilyName
    if ([MenuCheck]::State("$d\ziplyn.exe") -ne 0) { throw 'Expected a visible menu on first use' }
    foreach($expected in 2,0) {
        Invoke-CommandInDesktopPackage -PackageFamilyName $family -AppId Ziplyn -Command $test -Args 'explorer_menu_switch_is_package_only --exact'
        $timer=[Diagnostics.Stopwatch]::StartNew()
        do {
            Start-Sleep -Milliseconds 150
            $state=[MenuCheck]::State("$d\ziplyn.exe")
        } until ($state -eq $expected -or $timer.ElapsedMilliseconds -gt 10000)
        if($state -ne $expected){ throw "Expected menu state $expected, got $state" }
        Start-Sleep -Milliseconds 300
    }
    Write-Host 'PASS: packaged Settings switch changed IExplorerCommand from enabled to hidden and back'
} finally {
    Get-AppxPackage $identity | Where-Object InstallLocation -eq $d | Remove-AppxPackage
    if ((Split-Path $d) -eq $root -and (Test-Path -LiteralPath $d)) {
        Remove-Item -LiteralPath $d -Recurse -Force
    }
}
