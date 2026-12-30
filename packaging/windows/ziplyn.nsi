; Ziplyn Windows NSIS installer (zero WebView2 / zero VC++ redistributable).
; Invoke with: makensis /DVERSION=1.0.0 /DBIN_PATH=target\x86_64-pc-windows-msvc\release\ziplyn.exe /DDLL_PATH=target\x86_64-pc-windows-msvc\release\ziplyn_shell_ext.dll /DOUT_FILE=dist\Ziplyn-1.0.0-x64-setup.exe packaging\windows\ziplyn.nsi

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

!ifndef DLL_PATH
  !define DLL_PATH "..\..\target\x86_64-pc-windows-msvc\release\ziplyn_shell_ext.dll"
!endif

!define MUI_PAGE_CUSTOMFUNCTION_PRE WelcomePre
!insertmacro MUI_PAGE_WELCOME
Page custom ChooseScope SaveScope
!define MUI_PAGE_CUSTOMFUNCTION_PRE DirectoryPre
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE DirectoryLeave
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!include /CHARSET=UTF8 "scope.nsh"
!include "machine.nsh"

; Only names actually used by this and previous Ziplyn installers. A custom
; directory can contain unrelated files with the same prefix.
!macro CleanDllBackups flags
  Delete ${flags} "$INSTDIR\ziplyn_shell_ext.dll.old"
  Delete ${flags} "$INSTDIR\ziplyn_shell_ext.uninstall.old"
  StrCpy $3 0
  ${Do}
    Delete ${flags} "$INSTDIR\ziplyn_shell_ext.$3.old"
    IntOp $3 $3 + 1
  ${LoopUntil} $3 > 10
!macroend

Section "Ziplyn"
  StrCpy $CreatedMachineDir 0
  StrCpy $CheckNewMachineDir 0
  ${If} $Scope == "AllUsers"
    System::Call 'shell32::IsUserAnAdmin() i .r0'
    ${If} $0 != 1
      StrCmp $MachineChild 1 failed
      StrCmp $HasCustomDir 1 failed
      Call RunMachineSetup
      IfErrors failed
      Goto done
    ${EndIf}
    SetShellVarContext all
    ; Match .onInit: only enter the upgrade branch when a valid existing AllUsers
    ; directory was found; orphan HKLM\InstallLocation should reinstall cleanly.
    ${If} $MachineInstalledDir == ""
      StrCpy $CheckNewMachineDir 1
    ${EndIf}
    ; Re-validate on install to cover silent mode and close TOCTOU gaps.
    Call ValidateInstallPath
    IfErrors invalid_path
    Call CheckMachineOwnership
    IfErrors conflict
    ${If} $MachineInstalledDir != ""
      StrCpy $R0 $MachineInstalledDir
      Call NormalizePath
      IfErrors invalid_path
      StrCmp $R0 $INSTDIR 0 failed
      ReadRegStr $0 HKLM "${ARP}" "InstallScope"
      StrCmp $0 "AllUsers" 0 failed
      StrCpy $R0 $INSTDIR
      Call CheckNoReparseChain
      IfErrors invalid_path
      CreateDirectory "$INSTDIR"
      StrCpy $R0 $INSTDIR
      Call CheckNoReparseChain
      IfErrors invalid_path
    ${Else}
      ; Create any missing parent dirs without reparse points, then atomically
      ; create target dir so we never take over an existing, potentially writable folder.
      StrCpy $R0 $INSTDIR
      Call EnsureMachineParents
      IfErrors failed
      StrCpy $R0 $INSTDIR
      System::Call 'kernel32::CreateDirectoryW(w r10, p 0) i.r0'
      ${If} $0 == 0
        StrCpy $ErrMsg "$(ErrExistingDir)"
        System::Call 'kernel32::GetFileAttributesW(w r10) i.r0'
        StrCmp $0 -1 failed invalid_path
      ${EndIf}
      StrCpy $CreatedMachineDir 1
      System::Call 'kernel32::GetFileAttributesW(w r10) i.r0'
      ${If} $0 == -1
        Goto acl_cleanup_failed
      ${EndIf}
      IntOp $1 $0 & ${FILE_ATTRIBUTE_REPARSE_POINT}
      StrCmp $1 0 0 acl_cleanup_failed
      IntOp $1 $0 & ${FILE_ATTRIBUTE_DIRECTORY}
      StrCmp $1 0 acl_cleanup_failed
      StrCpy $R0 $INSTDIR
      Call CheckNoReparseChain
      IfErrors acl_cleanup_failed
    ${EndIf}
    ; Lock folder ACL before writing any binary or HKLM registration.
    StrCpy $R0 $INSTDIR
    Call SetMachineDirAcl
    IfErrors acl_cleanup_failed
    ; Persist scope before extraction so a failed first install is repairable.
    ClearErrors
    WriteRegStr HKLM "${ARP}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "${ARP}" "InstallScope" "$Scope"
    IfErrors failed
  ${Else}
    !insertmacro CheckPersonalToken
    Call ValidateInstallPath
    IfErrors invalid_path
  ${EndIf}

  ; Stage both binaries before changing either live file. Explorer can hold
  ; the old DLL open across an upgrade. Never schedule the live name for deletion.
  ClearErrors
  SetOutPath "$INSTDIR"
  IfErrors failed
  Delete "$INSTDIR\ziplyn.exe.new"
  Delete "$INSTDIR\ziplyn_shell_ext.dll.new"
  IfFileExists "$INSTDIR\ziplyn.exe.new" failed
  IfFileExists "$INSTDIR\ziplyn_shell_ext.dll.new" failed
  ClearErrors
  SetOverwrite try
  File "/oname=ziplyn.exe.new" "${BIN_PATH}"
  File "/oname=ziplyn_shell_ext.dll.new" "${DLL_PATH}"
  IfErrors failed
  IfFileExists "$INSTDIR\ziplyn.exe.new" 0 failed
  IfFileExists "$INSTDIR\ziplyn_shell_ext.dll.new" 0 failed
  SetOverwrite on
  !insertmacro CleanDllBackups ""
  StrCpy $1 0
  StrCpy $2 ""
  IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 dll_ready
  dll_rename_loop:
    StrCpy $2 "$INSTDIR\ziplyn_shell_ext.$1.old"
    ClearErrors
    Rename "$INSTDIR\ziplyn_shell_ext.dll" "$2"
    IfErrors 0 dll_ready
    IntOp $1 $1 + 1
    IntCmp $1 10 failed dll_rename_loop failed
  dll_ready:
  ClearErrors
  Rename "$INSTDIR\ziplyn_shell_ext.dll.new" "$INSTDIR\ziplyn_shell_ext.dll"
  IfErrors rollback
  System::Call 'kernel32::MoveFileExW(w "$INSTDIR\ziplyn.exe.new", w "$INSTDIR\ziplyn.exe", i 1) i.r0'
  StrCmp $0 0 restore_dll
  ${If} $2 != ""
    Delete "$2"
    ${If} $Scope == "AllUsers"
      IfFileExists "$2" 0 +3
        Delete /REBOOTOK "$2"
        SetRebootFlag false
    ${EndIf}
  ${EndIf}
!ifdef SPARSE_MSIX_PATH
  ${If} $Scope == "CurrentUser"
    File "/oname=ZiplynShell.msix" "${SPARSE_MSIX_PATH}"
  ${EndIf}
!endif
  File "..\..\LICENSE"
  File "..\..\NOTICE"
  File "..\..\THIRD_PARTY_LICENSES.md"

  ClearErrors
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  IfErrors failed
  WriteRegStr SHCTX "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${ARP}" "InstallScope" "$Scope"
  WriteRegStr SHCTX "${ARP}" "DisplayName" "Ziplyn"
  WriteRegStr SHCTX "${ARP}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${ARP}" "Publisher" "Ziplyn"
  WriteRegStr SHCTX "${ARP}" "DisplayIcon" "$INSTDIR\ziplyn.exe"
  WriteRegStr SHCTX "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  IfErrors failed
  CreateDirectory "$SMPROGRAMS\Ziplyn"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Ziplyn.lnk" "$INSTDIR\ziplyn.exe"
  CreateShortcut "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk" "$INSTDIR\Uninstall.exe"
  IfErrors failed

  ${If} $Scope == "AllUsers"
    Call RegisterMachine
    IfErrors failed
    System::Call 'shell32::SHChangeNotify(i 0x8000000, i 0, p 0, p 0)'
  ${Else}
    ClearErrors
    ExecWait '"$INSTDIR\ziplyn.exe" --register' $0
    IfErrors failed
    StrCmp $0 0 0 failed
  ${EndIf}
  Goto done
  restore_dll:
    Delete "$INSTDIR\ziplyn_shell_ext.dll"
  rollback:
    StrCmp $2 "" failed
    Rename "$2" "$INSTDIR\ziplyn_shell_ext.dll"
    Goto failed
  conflict:
    MessageBox MB_ICONSTOP "$(Conflict)" /SD IDOK
    SetErrorLevel 1
    Abort
  invalid_path:
    MessageBox MB_ICONSTOP "$ErrMsg" /SD IDOK
    SetErrorLevel 1
    Abort
  acl_cleanup_failed:
    ${If} $CreatedMachineDir == 1
      StrCpy $R0 $INSTDIR
      System::Call 'kernel32::RemoveDirectoryW(w r10)'
      StrCpy $CreatedMachineDir 0
    ${EndIf}
    StrCmp $ErrMsg "" failed
    MessageBox MB_ICONSTOP "$ErrMsg" /SD IDOK
    SetErrorLevel 1
    Abort
  failed:
    MessageBox MB_ICONSTOP "$(Failed)" /SD IDOK
    SetErrorLevel 1
    Abort
  done:
SectionEnd

Section "Uninstall"
  ; Fail before unregistering if the application is busy or the extension
  ; cannot be moved. Keep the uninstall record and original names for retry.
  IfFileExists "$INSTDIR\ziplyn.exe" 0 check_dll
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\ziplyn.exe", i 0x10000, i 7, p 0, i 3, i 0, p 0) p.r0'
  StrCmp $0 -1 failed
  System::Call 'kernel32::CloseHandle(p r0)'
  check_dll:
  StrCpy $2 ""
  IfFileExists "$INSTDIR\ziplyn_shell_ext.dll" 0 unregister
  Delete "$INSTDIR\ziplyn_shell_ext.uninstall.old"
  ClearErrors
  Rename "$INSTDIR\ziplyn_shell_ext.dll" "$INSTDIR\ziplyn_shell_ext.uninstall.old"
  IfErrors failed
  StrCpy $2 "$INSTDIR\ziplyn_shell_ext.uninstall.old"
  unregister:
  ${If} $Scope == "AllUsers"
    Call un.UnregisterMachine
    IfErrors restore
    System::Call 'shell32::SHChangeNotify(i 0x8000000, i 0, p 0, p 0)'
  ${Else}
    StrCpy $1 "--unregister"
    IfSilent +2
    StrCpy $1 "--unregister-interactive"
    ClearErrors
    ExecWait '"$INSTDIR\ziplyn.exe" $1' $0
    IfErrors restore
    StrCmp $0 0 0 restore
    ReadRegStr $0 HKLM "${SERVER}" ""
    ${If} $0 == "$INSTDIR\ziplyn_shell_ext.dll"
      MessageBox MB_ICONEXCLAMATION "$(Residue)" /SD IDOK
    ${EndIf}
  ${EndIf}
  Delete "$INSTDIR\ziplyn.exe"
  IfFileExists "$INSTDIR\ziplyn.exe" restore
  Delete "$INSTDIR\ziplyn.exe.new"
  Delete "$INSTDIR\ziplyn_shell_ext.dll.new"
  ${If} $Scope == "AllUsers"
    !insertmacro CleanDllBackups "/REBOOTOK"
  ${Else}
    Delete "$INSTDIR\ZiplynShell.msix"
    !insertmacro CleanDllBackups ""
  ${EndIf}
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.md"
  Delete "$INSTDIR\Uninstall.exe"
  ${If} $Scope == "AllUsers"
    RMDir /REBOOTOK "$INSTDIR"
  ${Else}
    RMDir "$INSTDIR"
  ${EndIf}
  Delete "$SMPROGRAMS\Ziplyn\Ziplyn.lnk"
  Delete "$SMPROGRAMS\Ziplyn\Uninstall Ziplyn.lnk"
  RMDir "$SMPROGRAMS\Ziplyn"
  DeleteRegKey SHCTX "${ARP}"
  Goto done
  restore:
    StrCmp $2 "" failed
    Rename "$2" "$INSTDIR\ziplyn_shell_ext.dll"
  failed:
    MessageBox MB_ICONSTOP "$(UnFailed)" /SD IDOK
    SetErrorLevel 1
    Abort
  done:
SectionEnd
