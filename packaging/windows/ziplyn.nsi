; Ziplyn Windows NSIS installer (zero WebView2 / zero VC++ redistributable).
; Invoke with: makensis /DVERSION=1.0.0 /DBIN_PATH=target\x86_64-pc-windows-msvc\release\ziplyn.exe /DOUT_FILE=dist\Ziplyn-1.0.0-x64-setup.exe packaging\windows\ziplyn.nsi

!include "MUI2.nsh"
!define MUI_ICON "..\icons\icon.ico"
!define MUI_UNICON "..\icons\icon.ico"

!ifndef VERSION
  !define VERSION "1.1.1"
!endif
!ifndef BIN_PATH
  !define BIN_PATH "..\..\target\x86_64-pc-windows-msvc\release\ziplyn.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\..\dist\Ziplyn-${VERSION}-x64-setup.exe"
!endif

Name "Ziplyn ${VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Ziplyn"
RequestExecutionLevel user
Unicode true
SetCompressor /SOLID lzma

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

Section "Ziplyn"
  SetOutPath "$INSTDIR"
  File "${BIN_PATH}"
!ifdef DLL_PATH
  Delete "$INSTDIR\ziplyn_shell_ext*.old"
  ClearErrors
  IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 dll_ready
    Delete "$INSTDIR\ziplyn_shell_ext.dll"
    IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 dll_ready
    Rename "$INSTDIR\ziplyn_shell_ext.dll" "$INSTDIR\ziplyn_shell_ext.dll.old"
    IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 dll_moved
      StrCpy $1 1
      dll_rename_loop:
        Rename "$INSTDIR\ziplyn_shell_ext.dll" "$INSTDIR\ziplyn_shell_ext.$1.old"
        IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 dll_moved_numbered
        IntOp $1 $1 + 1
        IntCmp $1 10 dll_rename_loop dll_rename_loop dll_ready
      dll_moved_numbered:
      Delete /REBOOTOK "$INSTDIR\ziplyn_shell_ext.$1.old"
      Goto dll_ready
    dll_moved:
    Delete /REBOOTOK "$INSTDIR\ziplyn_shell_ext.dll.old"
  dll_ready:
  ClearErrors
  File "/oname=ziplyn_shell_ext.dll" "${DLL_PATH}"
!endif
!ifdef SPARSE_MSIX_PATH
  File "/oname=ZiplynShell.msix" "${SPARSE_MSIX_PATH}"
!endif
  File "..\..\LICENSE"
  File "..\..\NOTICE"
  File "..\..\THIRD_PARTY_LICENSES.md"

  CreateDirectory "$SMPROGRAMS\Ziplyn"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Ziplyn.lnk" "$INSTDIR\ziplyn.exe"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk" "$INSTDIR\Uninstall.exe"

  ClearErrors
  ExecWait '"$INSTDIR\ziplyn.exe" --register' $0
  IfErrors registrationFailed
  StrCmp $0 0 registered
  registrationFailed:
    MessageBox MB_ICONSTOP "Ziplyn could not register Windows file types." /SD IDOK
    SetErrorLevel 1
  registered:

  ; Add/Remove Programs metadata
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayName" "Ziplyn"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "Publisher" "Ziplyn"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayIcon" "$INSTDIR\ziplyn.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteUninstaller "$INSTDIR\Uninstall.exe"
SectionEnd

Section "Uninstall"
  StrCpy $1 "--unregister"
  IfSilent +2
  StrCpy $1 "--unregister-interactive"
  ClearErrors
  ExecWait '"$INSTDIR\ziplyn.exe" $1' $0
  IfErrors failed
  StrCmp $0 0 cleaned
  failed:
    SetErrorLevel 1
    Abort "Cannot remove Ziplyn integration."
  cleaned:
  Delete "$INSTDIR\ziplyn.exe"
  Delete /REBOOTOK "$INSTDIR\ziplyn_shell_ext.dll"
  Delete /REBOOTOK "$INSTDIR\ziplyn_shell_ext*.old"
  Delete "$INSTDIR\ZiplynShell.msix"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /REBOOTOK "$INSTDIR"

  Delete "$SMPROGRAMS\Ziplyn\Ziplyn.lnk"
  Delete "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk"
  RMDir "$SMPROGRAMS\Ziplyn"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn"
SectionEnd
