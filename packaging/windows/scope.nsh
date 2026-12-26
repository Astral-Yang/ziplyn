; The bootstrap stays asInvoker. Only an explicit machine choice or an existing
; machine upgrade can reach runas. Never pass a directory to the elevated child.
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "WordFunc.nsh"
!include "nsDialogs.nsh"

!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn"
!define MACHINE_DIR "$PROGRAMFILES64\Ziplyn"
Var Scope
Var Previous
Var Requested
Var BothScopes
Var MachineChild
Var ChoiceAll
Var ChoiceUser

LangString ScopeTitle ${LANG_ENGLISH} "Installation scope"
LangString ScopeTitle ${LANG_SIMPCHINESE} "安装范围"
LangString ScopeHint ${LANG_ENGLISH} "Choose who can use Ziplyn on this computer."
LangString ScopeHint ${LANG_SIMPCHINESE} "请选择这台计算机上可以使用 Ziplyn 的用户。"
LangString UserLabel ${LANG_ENGLISH} "Only for me (recommended)"
LangString UserLabel ${LANG_SIMPCHINESE} "仅为当前用户安装（推荐）"
LangString AllLabel ${LANG_ENGLISH} "For all users (requires administrator rights)"
LangString AllLabel ${LANG_SIMPCHINESE} "为所有用户安装（需要管理员权限）"
LangString UacHint ${LANG_ENGLISH} "UAC is disabled. Windows may ignore the per-user Explorer menu. Consider installing for all users."
LangString UacHint ${LANG_SIMPCHINESE} "UAC 已关闭，Windows 可能忽略个人版右键菜单。建议选择为所有用户安装。"
LangString UpgradeHint ${LANG_ENGLISH} "Upgrades keep the existing scope and location. Uninstall Ziplyn first to change scope."
LangString UpgradeHint ${LANG_SIMPCHINESE} "升级将保留已有的安装范围和位置。如需更改，请先卸载旧版 Ziplyn。"
LangString Failed ${LANG_ENGLISH} "Setup could not finish. Check permissions, close Ziplyn and Explorer windows, then retry."
LangString Failed ${LANG_SIMPCHINESE} "未完成安装。请检查权限，关闭 Ziplyn 和资源管理器窗口后重试。"
LangString UnFailed ${LANG_ENGLISH} "Could not remove this installation. Check its location and permissions, close Ziplyn and retry."
LangString UnFailed ${LANG_SIMPCHINESE} "无法卸载。请检查安装位置和权限，关闭 Ziplyn 后重试。"
LangString Residue ${LANG_ENGLISH} "A machine-wide Explorer extension still references this folder. Ask an administrator to remove that registration."
LangString Residue ${LANG_SIMPCHINESE} "计算机级菜单扩展仍指向此目录，请联系管理员清理该注册。"

LangString ElevatedUser ${LANG_ENGLISH} "For a personal installation, start setup or removal without Run as administrator."
LangString ElevatedUser ${LANG_SIMPCHINESE} "请直接打开个人版安装或卸载程序，不要使用“以管理员身份运行”。"
LangString Conflict ${LANG_ENGLISH} "Another installation owns a machine registration. Ask an administrator to check it before continuing."
LangString Conflict ${LANG_SIMPCHINESE} "检测到属于其他安装的计算机级注册，请先联系管理员检查。"

; Don't trust EnableLUA alone: a change may still be waiting for a reboot.
; Allow the unsplit admin token on machines where UAC is already off.
!macro CheckPersonalToken
  System::Call 'shell32::IsUserAnAdmin() i .r6'
  ${If} $6 == 1
    StrCpy $9 0
    ClearErrors
    ReadRegDWORD $6 HKLM "Software\Microsoft\Windows\CurrentVersion\Policies\System" "EnableLUA"
    ${IfNot} ${Errors}
    ${AndIf} $6 == 0
      ; TOKEN_QUERY, TokenElevationType (18), TokenElevationTypeDefault (1).
      System::Call 'advapi32::OpenProcessToken(p -1, i 8, *p .r7) i.r6'
      ${If} $6 != 0
        System::Call 'advapi32::GetTokenInformation(p r7, i 18, *i .r8, i 4, *i .r6) i.r9'
        System::Call 'kernel32::CloseHandle(p r7)'
        StrCmp $8 1 +2
          StrCpy $9 0
      ${EndIf}
    ${EndIf}
    ${If} $9 == 0
      MessageBox MB_ICONSTOP "$(ElevatedUser)" /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}
!macroend

Function .onInit
  SetRegView 64
  SetShellVarContext current
  StrCpy $Scope "CurrentUser"
  ${GetParameters} $0
  ${GetOptions} $0 "/MachineChild" $1
  ${IfNot} ${Errors}
    StrCmp $0 "/S /AllUsers /MachineChild" 0 invalid
    IfSilent +2
      Goto invalid
    StrCpy $Scope "AllUsers"
    StrCpy $MachineChild 1
    ; The consenting administrator might be another account. Never consult its HKCU.
    System::Call 'shell32::IsUserAnAdmin() i .r1'
    StrCmp $1 1 +2
      Goto invalid
    Return
  ${EndIf}

  ; GetOptions also matches prefixes and embedded switches. Only consume
  ; complete options. NSIS has already removed the trailing /D= path.
  StrCpy $2 1
  ${Do}
    ClearErrors
    ${WordFind} " $0 " " " "E+$2" $1
    ${If} ${Errors}
      ${Break}
    ${EndIf}
    ${If} $1 == "/AllUsers"
      StrCmp $Requested "" 0 invalid
      StrCpy $Requested "AllUsers"
    ${ElseIf} $1 == "/CurrentUser"
      StrCmp $Requested "" 0 invalid
      StrCpy $Requested "CurrentUser"
    ${ElseIf} $1 != "/S"
    ${AndIf} $1 != "/NCRC"
      Goto invalid
    ${EndIf}
    IntOp $2 $2 + 1
  ${Loop}

  ReadRegStr $2 HKLM "${ARP}" "InstallScope"
  ReadRegStr $3 HKLM "${ARP}" "InstallLocation"
  ${If} $2 == "AllUsers"
  ${AndIf} $3 == "${MACHINE_DIR}"
    StrCpy $Previous "AllUsers"
    ; An explicit machine upgrade must not depend on another account's HKCU.
    StrCmp $Requested "AllUsers" resolved
  ${EndIf}
  ReadRegStr $1 HKCU "${ARP}" "UninstallString"
  ${If} $1 != ""
    ReadRegStr $INSTDIR HKCU "${ARP}" "InstallLocation"
    ${If} $INSTDIR == ""
      ; Older NSIS versions stored only a quoted command, including custom paths.
      StrCpy $3 $1 1
      StrCmp $3 '"' 0 invalid
      StrCpy $3 $1 -1 1
      ${GetParent} "$3" $INSTDIR
    ${EndIf}
    StrCmp $INSTDIR "" invalid
    StrCmp $1 '"$INSTDIR\Uninstall.exe"' 0 invalid
    ; An orphaned uninstall string alone must not redirect a new install.
    IfFileExists "$INSTDIR\Uninstall.exe" user_found
    IfFileExists "$INSTDIR\ziplyn.exe" user_found
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Ziplyn"
    Goto resolved
    user_found:
    ${If} $Previous == "AllUsers"
      StrCpy $BothScopes 1
    ${EndIf}
    StrCpy $Previous "CurrentUser"
  ${EndIf}
  resolved:
  ${If} $Previous != ""
    StrCpy $Scope $Previous
  ${EndIf}
  ${If} $Requested != ""
    StrCpy $Scope $Requested
  ${EndIf}
  ${If} $Previous != ""
  ${AndIf} $Scope != $Previous
    MessageBox MB_ICONSTOP "$(UpgradeHint)" /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  Return
  invalid:
    SetErrorLevel 1
    Abort
FunctionEnd

Function ChooseScope
  StrCmp $MachineChild 1 0 +2
    Abort
  !insertmacro MUI_HEADER_TEXT "$(ScopeTitle)" "$(ScopeHint)"
  nsDialogs::Create 1018
  Pop $0
  StrCmp $0 error 0 +2
    Abort
  ${NSD_CreateRadioButton} 0 4u 100% 13u "$(UserLabel)"
  Pop $ChoiceUser
  ${NSD_CreateRadioButton} 0 28u 100% 13u "$(AllLabel)"
  Pop $ChoiceAll
  ${NSD_CreateLabel} 12u 44u 95% 14u "${MACHINE_DIR}"
  Pop $0
  ${If} $Scope == "AllUsers"
    ${NSD_Check} $ChoiceAll
  ${Else}
    ${NSD_Check} $ChoiceUser
  ${EndIf}
  ${If} $Previous != ""
  ${AndIf} $BothScopes != 1
    EnableWindow $ChoiceUser 0
    EnableWindow $ChoiceAll 0
    ${NSD_CreateLabel} 0 64u 100% 30u "$(UpgradeHint)"
    Pop $0
  ${EndIf}
  ClearErrors
  ReadRegDWORD $0 HKLM "Software\Microsoft\Windows\CurrentVersion\Policies\System" "EnableLUA"
  ${IfNot} ${Errors}
  ${AndIf} $0 == 0
    ${NSD_CreateLabel} 0 98u 100% 36u "$(UacHint)"
    Pop $0
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function SaveScope
  ${If} $Previous != ""
  ${AndIf} $BothScopes != 1
    Return
  ${EndIf}
  ${NSD_GetState} $ChoiceAll $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $Scope "AllUsers"
  ${Else}
    StrCpy $Scope "CurrentUser"
  ${EndIf}
FunctionEnd

Function DirectoryPre
  ${If} $Scope == "AllUsers"
  ${OrIf} $Previous != ""
    Abort
  ${EndIf}
FunctionEnd

; ExecShellWait does not return the child exit code. Use SHELLEXECUTEINFOW
; (32-bit NSIS, SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC) to propagate failures.
Function RunMachineSetup
  System::Call '*(&w6 "runas") p.r0'
  System::Call '*(&w${NSIS_MAX_STRLEN} "$EXEPATH") p.r1'
  System::Call '*(&w32 "/S /AllUsers /MachineChild") p.r2'
  System::Call '*(i 60, i 0x140, p $HWNDPARENT, p r0, p r1, p r2, p 0, i 1, p 0, p 0, p 0, p 0, i 0, p 0, p 0) p.r3'
  System::Call 'shell32::ShellExecuteExW(p r3) i.r4'
  System::Call '*$3(i,i,p,p,p,p,p,i,p,p,p,p,i,p,p .r5)'
  System::Free $3
  System::Free $2
  System::Free $1
  System::Free $0
  StrCmp $4 0 failed
  StrCmp $5 0 failed
  System::Call 'kernel32::WaitForSingleObject(p r5, i -1) i.r4'
  System::Call 'kernel32::GetExitCodeProcess(p r5, *i .r0) i.r1'
  System::Call 'kernel32::CloseHandle(p r5)'
  StrCmp $4 0 0 failed
  StrCmp $1 0 failed
  StrCmp $0 0 0 failed
  ClearErrors
  Return
  failed:
    SetErrors
FunctionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext current
  StrCpy $Scope "CurrentUser"
  ${GetParameters} $0
  ${GetOptions} $0 "/MachineChild" $1
  ${IfNot} ${Errors}
    StrCpy $MachineChild 1
  ${EndIf}
  ReadRegStr $0 HKLM "${ARP}" "InstallLocation"
  ${If} $INSTDIR == "${MACHINE_DIR}"
    StrCmp $0 $INSTDIR 0 invalid
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    IntOp $0 $0 & 0x400
    StrCmp $0 0 0 invalid
    ReadRegStr $0 HKLM "${ARP}" "InstallScope"
    StrCmp $0 "AllUsers" 0 invalid
    System::Call 'shell32::IsUserAnAdmin() i .r1'
    ${If} $1 != 1
      StrCmp $MachineChild 1 invalid
      StrCpy $0 "/MachineChild"
      IfSilent 0 +2
        StrCpy $0 "/S /MachineChild"
      ClearErrors
      ExecShell "runas" "${MACHINE_DIR}\Uninstall.exe" "$0"
      IfErrors invalid
      Quit
    ${EndIf}
    StrCpy $Scope "AllUsers"
    SetShellVarContext all
  ${Else}
    StrCmp $MachineChild 1 invalid
    !insertmacro CheckPersonalToken
    ReadRegStr $0 HKCU "${ARP}" "InstallLocation"
    StrCmp $0 $INSTDIR 0 invalid
    ReadRegStr $0 HKCU "${ARP}" "InstallScope"
    StrCmp $0 "CurrentUser" 0 invalid
    ReadRegStr $0 HKCU "${ARP}" "UninstallString"
    StrCmp $0 '"$INSTDIR\Uninstall.exe"' 0 invalid
  ${EndIf}
  Return
  invalid:
    MessageBox MB_ICONSTOP "$(UnFailed)" /SD IDOK
    SetErrorLevel 1
    Abort
FunctionEnd
