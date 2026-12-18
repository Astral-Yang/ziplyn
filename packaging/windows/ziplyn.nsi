; Ziplyn Windows NSIS installer (zero WebView2 / zero VC++ redistributable).
; Invoke with: makensis /DVERSION=1.0.0 /DBIN_PATH=target\x86_64-pc-windows-msvc\release\ziplyn.exe /DOUT_FILE=dist\Ziplyn-1.0.0-x64-setup.exe packaging\windows\ziplyn.nsi

!include "MUI2.nsh"
!define MUI_ICON "..\icons\icon.ico"
!define MUI_UNICON "..\icons\icon.ico"

!ifndef VERSION
  !define VERSION "1.0.0"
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

!macro REGISTER_EXT EXT
  WriteRegStr HKCU "Software\Classes\.${EXT}\OpenWithProgids" "Ziplyn.Archive" ""
!macroend

!macro UNREGISTER_EXT EXT
  DeleteRegValue HKCU "Software\Classes\.${EXT}\OpenWithProgids" "Ziplyn.Archive"
!macroend

Section "Ziplyn"
  SetOutPath "$INSTDIR"
  File "${BIN_PATH}"
  File "..\..\LICENSE"
  File "..\..\NOTICE"
  File "..\..\THIRD_PARTY_LICENSES.md"

  CreateDirectory "$SMPROGRAMS\Ziplyn"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Ziplyn.lnk" "$INSTDIR\ziplyn.exe"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk" "$INSTDIR\Uninstall.exe"

  ; Register ProgID & OpenWithProgids (per-user, no admin required)
  WriteRegStr HKCU "Software\Classes\Ziplyn.Archive" "" "Ziplyn Archive"
  WriteRegStr HKCU "Software\Classes\Ziplyn.Archive\DefaultIcon" "" "$INSTDIR\ziplyn.exe,0"
  WriteRegStr HKCU "Software\Classes\Ziplyn.Archive\shell\open\command" "" '"$INSTDIR\ziplyn.exe" "%1"'

  !insertmacro REGISTER_EXT "zip"
  !insertmacro REGISTER_EXT "7z"
  !insertmacro REGISTER_EXT "rar"
  !insertmacro REGISTER_EXT "tar"
  !insertmacro REGISTER_EXT "gz"
  !insertmacro REGISTER_EXT "tgz"
  !insertmacro REGISTER_EXT "bz2"
  !insertmacro REGISTER_EXT "xz"
  !insertmacro REGISTER_EXT "zst"
  !insertmacro REGISTER_EXT "lz4"
  !insertmacro REGISTER_EXT "cab"
  !insertmacro REGISTER_EXT "iso"
  !insertmacro REGISTER_EXT "deb"
  !insertmacro REGISTER_EXT "rpm"
  !insertmacro REGISTER_EXT "cpio"
  !insertmacro REGISTER_EXT "xar"
  !insertmacro REGISTER_EXT "pkg"

  ; Add/Remove Programs metadata
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayName" "Ziplyn"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "Publisher" "Ziplyn"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "DisplayIcon" "$INSTDIR\ziplyn.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteUninstaller "$INSTDIR\Uninstall.exe"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\ziplyn.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\Ziplyn\Ziplyn.lnk"
  Delete "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk"
  RMDir "$SMPROGRAMS\Ziplyn"

  !insertmacro UNREGISTER_EXT "zip"
  !insertmacro UNREGISTER_EXT "7z"
  !insertmacro UNREGISTER_EXT "rar"
  !insertmacro UNREGISTER_EXT "tar"
  !insertmacro UNREGISTER_EXT "gz"
  !insertmacro UNREGISTER_EXT "tgz"
  !insertmacro UNREGISTER_EXT "bz2"
  !insertmacro UNREGISTER_EXT "xz"
  !insertmacro UNREGISTER_EXT "zst"
  !insertmacro UNREGISTER_EXT "lz4"
  !insertmacro UNREGISTER_EXT "cab"
  !insertmacro UNREGISTER_EXT "iso"
  !insertmacro UNREGISTER_EXT "deb"
  !insertmacro UNREGISTER_EXT "rpm"
  !insertmacro UNREGISTER_EXT "cpio"
  !insertmacro UNREGISTER_EXT "xar"
  !insertmacro UNREGISTER_EXT "pkg"

  DeleteRegKey HKCU "Software\Classes\Ziplyn.Archive"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn"
SectionEnd
