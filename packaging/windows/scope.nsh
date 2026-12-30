; The bootstrap stays asInvoker. Only an explicit machine choice or an existing
; machine upgrade can reach runas. Never pass a directory to the elevated child.
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "WordFunc.nsh"
!include "nsDialogs.nsh"

!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn"
!define MACHINE_DIR "$PROGRAMFILES64\Ziplyn"
!define MAX_INSTALL_PATH 220
!define FILE_ATTRIBUTE_DIRECTORY 0x10
!define FILE_ATTRIBUTE_REPARSE_POINT 0x400
!define SDDL_MACHINE_DIR "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;AC)"

Var Scope
Var Previous
Var Requested
Var BothScopes
Var MachineChild
Var HasCustomDir
Var MachineInstalledDir
Var UserInstalledDir
Var CreatedMachineDir
Var CheckNewMachineDir
Var ErrMsg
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
LangString AllHint ${LANG_ENGLISH} "Default: "
LangString AllHint ${LANG_SIMPCHINESE} "默认："
LangString UacHint ${LANG_ENGLISH} "UAC is disabled. Windows may ignore the per-user Explorer menu. Consider installing for all users."
LangString UacHint ${LANG_SIMPCHINESE} "UAC 已关闭，Windows 可能忽略个人版右键菜单。建议选择为所有用户安装。"
LangString UpgradeHint ${LANG_ENGLISH} "Upgrades keep the existing scope and location. Uninstall Ziplyn first to change scope or location."
LangString UpgradeHint ${LANG_SIMPCHINESE} "升级将保留已有的安装范围和位置。如需更改范围或目录，请先卸载旧版 Ziplyn。"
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

LangString ErrInvalidPath ${LANG_ENGLISH} "The selected installation folder is invalid. Choose a local folder that is not empty, too long, a drive root, a network path, or a relative path."
LangString ErrInvalidPath ${LANG_SIMPCHINESE} "所选安装目录无效。请选择有效的本地文件夹，不能是空路径、过长路径、盘符根目录、网络路径或相对路径。"
LangString ErrReparsePoint ${LANG_ENGLISH} "The selected folder or one of its parent folders is a symbolic link or junction, which is not allowed."
LangString ErrReparsePoint ${LANG_SIMPCHINESE} "所选目录或其上级目录包含符号链接或目录联接，出于安全考虑无法安装到此位置。"
LangString ErrUserConflict ${LANG_ENGLISH} "This folder is reserved for an all-users installation. Choose a different folder."
LangString ErrUserConflict ${LANG_SIMPCHINESE} "此目录与所有用户版 Ziplyn 冲突，请选择其他目录。"
LangString ErrMachineLocation ${LANG_ENGLISH} "For an all-users installation, do not choose a user profile, temporary, or Windows system folder."
LangString ErrMachineLocation ${LANG_SIMPCHINESE} "为所有用户安装时，不能选择用户目录、临时目录或 Windows 系统目录。"
LangString ErrExistingDir ${LANG_ENGLISH} "For a first-time all-users installation, choose a new folder that does not already exist."
LangString ErrExistingDir ${LANG_SIMPCHINESE} "首次为所有用户安装时，请选择一个尚不存在的新目录，不能接管已有目录。"
LangString ErrAclFailed ${LANG_ENGLISH} "Could not secure permissions on the installation folder. Setup has stopped without installing."
LangString ErrAclFailed ${LANG_SIMPCHINESE} "无法为安装目录设置安全权限，安装已中止且未写入任何文件。"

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

; Shared path helpers compiled for both installer ("") and uninstaller ("un.").
; Uses $R0-$R6 to avoid clobbering caller $0-$9.
!macro DefinePathHelpers UN
  ; Input: $R0 = raw path. Output: $R0 = normalized path (no trailing '\' except drive root).
  ; Sets errors on empty, relative, UNC/device path, NTFS ADS, illegal quote, or overly long path.
  Function ${UN}NormalizePath
    StrCmp $R0 "" np_err
    ; Reject UNC/device paths (\\server\share, \\?\..., \\.\...) and // paths.
    StrCpy $R1 $R0 2
    StrCmp $R1 "\\" np_err
    StrCpy $R1 $R0 2
    StrCmp $R1 "//" np_err
    ; Require local drive-letter root: [A-Za-z]:\ or [A-Za-z]:/
    StrLen $R2 $R0
    IntCmp $R2 3 np_err +1 +1
    StrCpy $R1 $R0 1 1
    StrCmp $R1 ":" 0 np_err
    StrCpy $R1 $R0 1 2
    ${If} $R1 != "\"
    ${AndIf} $R1 != "/"
      Goto np_err
    ${EndIf}
    StrCpy $R1 $R0 1
    System::Call '*(&w2 r11) p.r13'
    System::Call '*$R3(&i2 .r14)'
    System::Free $R3
    ${IfNot} $R4 >= 65
      Goto np_err
    ${EndIf}
    ${If} $R4 > 90
      ${If} $R4 < 97
        Goto np_err
      ${EndIf}
      ${If} $R4 > 122
        Goto np_err
      ${EndIf}
    ${EndIf}
    ; Reject embedded quotes (defensive) and extra ':' (NTFS ADS streams).
    StrCpy $R3 2
    ${While} $R3 < $R2
      StrCpy $R1 $R0 1 $R3
      StrCmp $R1 '"' np_err
      StrCmp $R1 ':' np_err
      IntOp $R3 $R3 + 1
    ${EndWhile}
    ; Canonicalize with GetFullPathNameW (pass register directly, no quote interpolation).
    System::Call 'kernel32::GetFullPathNameW(w r10, i ${NSIS_MAX_STRLEN}, w .r11, p 0) i.r12'
    StrCmp $R2 0 np_err
    IntCmp $R2 ${NSIS_MAX_STRLEN} np_err +1 np_err
    StrCpy $R0 $R1
    ; Re-verify normalized result is still a local drive path.
    StrCpy $R1 $R0 2
    StrCmp $R1 "\\" np_err
    StrCpy $R1 $R0 1 1
    StrCmp $R1 ":" 0 np_err
    StrCpy $R1 $R0 1 2
    StrCmp $R1 "\" 0 np_err
    ; Strip trailing backslashes except for drive root (e.g. C:\).
    ${Do}
      StrLen $R2 $R0
      IntCmp $R2 3 np_trimmed np_trimmed +1
      IntOp $R3 $R2 - 1
      StrCpy $R1 $R0 1 $R3
      StrCmp $R1 "\" 0 np_trimmed
      StrCpy $R0 $R0 $R3
    ${Loop}
    np_trimmed:
    StrLen $R2 $R0
    IntCmp $R2 ${MAX_INSTALL_PATH} +1 +1 np_err
    ClearErrors
    Return
    np_err:
      SetErrors
  FunctionEnd

  ; Input: $R0 = normalized path.
  ; Verifies $R0 (if existing) and every existing ancestor are directories and not reparse points.
  Function ${UN}CheckNoReparseChain
    Push $R0
    Push $R1
    Push $R2
    Push $R3
    ${Do}
      System::Call 'kernel32::GetFileAttributesW(w r10) i.r11'
      ${If} $R1 != -1
        IntOp $R2 $R1 & ${FILE_ATTRIBUTE_REPARSE_POINT}
        StrCmp $R2 0 0 rc_err
        IntOp $R2 $R1 & ${FILE_ATTRIBUTE_DIRECTORY}
        StrCmp $R2 0 rc_err
      ${EndIf}
      StrLen $R2 $R0
      IntCmp $R2 3 rc_ok rc_ok +1
      ${GetParent} "$R0" $R3
      StrCmp $R3 "" rc_ok
      StrCmp $R3 "$R0" rc_ok
      StrLen $R2 $R3
      IntCmp $R2 2 0 +2 +2
        StrCpy $R3 "$R3\"
      StrCpy $R0 $R3
    ${Loop}
    rc_ok:
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
      ClearErrors
      Return
    rc_err:
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
      SetErrors
  FunctionEnd
!macroend

!insertmacro DefinePathHelpers ""
!insertmacro DefinePathHelpers "un."

; Input: $R0 = candidate normalized path, $R1 = base directory (raw).
; Output: $R2 = 1 if candidate equals base or is a descendant (case-insensitive, boundary-safe), else 0.
Function IsPathUnderOrEqual
  StrCpy $R2 0
  StrCmp $R1 "" ipu_done
  Push $R0
  StrCpy $R0 $R1
  Call NormalizePath
  IfErrors ipu_skip
  StrCpy $R1 $R0
  Pop $R0
  ; Exact match (case-insensitive).
  StrCpy $R2 0
  StrCmp $R0 $R1 0 ipu_check_prefix
    StrCpy $R2 1
    Return
  ipu_check_prefix:
  StrLen $R3 $R1
  IntCmp $R3 3 ipu_root ipu_root +1
    StrCpy $R4 "$R1\"
    Goto ipu_compare
  ipu_root:
    StrCpy $R4 $R1
  ipu_compare:
  StrLen $R3 $R4
  StrCpy $R5 $R0 $R3
  StrCmp $R5 $R4 0 ipu_done
    StrCpy $R2 1
    Return
  ipu_skip:
    Pop $R0
  ipu_done:
    StrCpy $R2 0
FunctionEnd

; Expand 8.3 short path segments for an existing path or its longest existing ancestor.
; Input: $R0 = normalized path. Output: $R0 = long normalized path (when resolvable).
Function ExpandLongPrefix
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  StrCpy $R1 $R0
  StrCpy $R2 0
  ${Do}
    System::Call 'kernel32::GetFileAttributesW(w r11) i.r13'
    ${If} $R3 != -1
      System::Call 'kernel32::GetLongPathNameW(w r11, w .r14, i ${NSIS_MAX_STRLEN}) i.r13'
      ${If} $R3 != 0
      ${AndIf} $R3 < ${NSIS_MAX_STRLEN}
        StrCpy $R1 $R4
      ${EndIf}
      ${Break}
    ${EndIf}
    StrLen $R3 $R1
    IntCmp $R3 3 elp_restore elp_restore +1
    ${GetParent} "$R1" $R4
    StrCmp $R4 "" elp_restore
    StrCmp $R4 "$R1" elp_restore
    StrLen $R3 $R4
    IntOp $R3 $R3 + 1
    StrCpy $R3 $R1 "" $R3
    Push $R3
    IntOp $R2 $R2 + 1
    StrLen $R3 $R4
    IntCmp $R3 2 0 +2 +2
      StrCpy $R4 "$R4\"
    StrCpy $R1 $R4
  ${Loop}
  elp_restore:
  ${While} $R2 > 0
    Pop $R3
    IntOp $R2 $R2 - 1
    StrLen $R4 $R1
    ${If} $R4 <= 3
      StrCpy $R1 "$R1$R3"
    ${Else}
      StrCpy $R1 "$R1\$R3"
    ${EndIf}
  ${EndWhile}
  StrCpy $R0 $R1
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
FunctionEnd

; Check whether raw Windows command line contains /D= (NSIS strips trailing /D= before .onInit).
; Skip argv[0] first so a folder name containing "/D=" cannot falsely trigger $HasCustomDir.
Function CheckHasCustomDir
  StrCpy $HasCustomDir 0
  System::Call 'kernel32::GetCommandLineW() w .r0'
  StrLen $1 $0
  StrCpy $2 0
  StrCpy $3 $0 1 0
  ${If} $3 == '"'
    StrCpy $2 1
    ${While} $2 < $1
      StrCpy $3 $0 1 $2
      IntOp $2 $2 + 1
      StrCmp $3 '"' chcd_args
    ${EndWhile}
    Return
  ${Else}
    ${While} $2 < $1
      StrCpy $3 $0 1 $2
      ${If} $3 == " "
      ${OrIf} $3 == "$\t"
        ${Break}
      ${EndIf}
      IntOp $2 $2 + 1
    ${EndWhile}
  ${EndIf}
  chcd_args:
  IntOp $1 $1 - 4
  ${While} $2 <= $1
    StrCpy $3 $0 4 $2
    ${If} $3 == " /D="
    ${OrIf} $3 == "$\t/D="
      StrCpy $HasCustomDir 1
      Return
    ${EndIf}
    IntOp $2 $2 + 1
  ${EndWhile}
FunctionEnd

; Check if $R0 equals or sits under forbidden base $R1 (after long-path expansion).
Function CheckForbiddenBase
  StrCmp $R1 "" cfb_ok
  Push $R0
  StrCpy $R0 $R1
  Call ExpandLongPrefix
  StrCpy $R1 $R0
  Pop $R0
  Call IsPathUnderOrEqual
  StrCmp $R2 0 cfb_ok
    SetErrors
    Return
  cfb_ok:
    ClearErrors
FunctionEnd

; Validate $INSTDIR against $Scope. Sets $INSTDIR to normalized path on success.
; On error, sets $ErrMsg and sets error flag.
Function ValidateInstallPath
  StrCpy $ErrMsg "$(ErrInvalidPath)"
  StrCpy $R0 $INSTDIR
  Call NormalizePath
  IfErrors vip_err
  ; Reject drive root (e.g. C:\).
  ${GetRoot} "$R0" $R1
  StrCmp $R0 "$R1\" vip_err
  StrCmp $R0 "$R1" vip_err
  ; Reject reparse points on target or any existing ancestor.
  Call CheckNoReparseChain
  ${If} ${Errors}
    StrCpy $ErrMsg "$(ErrReparsePoint)"
    Goto vip_err
  ${EndIf}
  StrCpy $INSTDIR $R0
  ; Expand 8.3 names into $R0 only for boundary comparisons.
  Call ExpandLongPrefix

  ${If} $Scope == "AllUsers"
    ; Forbid user profile, temp, Users root, and Windows system directories.
    ReadEnvStr $R1 "USERPROFILE"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ReadEnvStr $R1 "LOCALAPPDATA"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ReadEnvStr $R1 "APPDATA"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ReadEnvStr $R1 "TEMP"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ReadEnvStr $R1 "TMP"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$PROFILE"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$LOCALAPPDATA"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$APPDATA"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$TEMP"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ; System Users root (e.g. C:\Users): derived from PUBLIC parent or SystemDrive\Users.
    ReadEnvStr $R1 "PUBLIC"
    ${If} $R1 != ""
      ${GetParent} "$R1" $R1
      Call CheckForbiddenBase
      IfErrors vip_machine_loc
    ${Else}
      ReadEnvStr $R1 "SystemDrive"
      ${If} $R1 != ""
        StrCpy $R1 "$R1\Users"
        Call CheckForbiddenBase
        IfErrors vip_machine_loc
      ${EndIf}
    ${EndIf}
    ReadEnvStr $R1 "SystemRoot"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$WINDIR"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    StrCpy $R1 "$SYSDIR"
    Call CheckForbiddenBase
    IfErrors vip_machine_loc
    ; On first-time AllUsers install, never take over a pre-existing directory.
    ${If} $CheckNewMachineDir == 1
      System::Call 'kernel32::GetFileAttributesW(w r10) i.r11'
      ${If} $R1 != -1
        StrCpy $ErrMsg "$(ErrExistingDir)"
        Goto vip_err
      ${EndIf}
    ${EndIf}
  ${Else}
    ; CurrentUser: forbid default machine directory and any recorded HKLM InstallLocation.
    Push $R0
    StrCpy $R0 "${MACHINE_DIR}"
    Call NormalizePath
    ${IfNot} ${Errors}
      Call ExpandLongPrefix
      StrCpy $R1 $R0
      Pop $R0
      StrCmp $R0 $R1 0 +3
        StrCpy $ErrMsg "$(ErrUserConflict)"
        Goto vip_err
    ${Else}
      Pop $R0
    ${EndIf}
    ClearErrors
    ReadRegStr $R1 HKLM "${ARP}" "InstallLocation"
    ${If} $R1 != ""
      Push $R0
      StrCpy $R0 $R1
      Call NormalizePath
      ${IfNot} ${Errors}
        Call ExpandLongPrefix
        StrCpy $R1 $R0
        Pop $R0
        StrCmp $R0 $R1 0 +3
          StrCpy $ErrMsg "$(ErrUserConflict)"
          Goto vip_err
      ${Else}
        Pop $R0
      ${EndIf}
      ClearErrors
    ${EndIf}
  ${EndIf}
  ClearErrors
  Return
  vip_machine_loc:
    StrCpy $ErrMsg "$(ErrMachineLocation)"
  vip_err:
    SetErrors
FunctionEnd

; Ensure every missing ancestor directory of $R0 exists without creating $R0 itself.
; Verifies no ancestor is a reparse point or non-directory.
Function EnsureMachineParents
  Push $R0
  Call CheckNoReparseChain
  Pop $R0
  IfErrors emp_fail_empty
  StrCpy $R1 $R0
  StrCpy $R2 0
  emp_find:
    ${GetParent} "$R1" $R3
    StrCmp $R3 "" emp_create
    StrCmp $R3 "$R1" emp_create
    StrLen $R4 $R3
    IntCmp $R4 2 0 +2 +2
      StrCpy $R3 "$R3\"
    System::Call 'kernel32::GetFileAttributesW(w r13) i.r14'
    ${If} $R4 != -1
      IntOp $R5 $R4 & ${FILE_ATTRIBUTE_REPARSE_POINT}
      StrCmp $R5 0 0 emp_fail
      IntOp $R5 $R4 & ${FILE_ATTRIBUTE_DIRECTORY}
      StrCmp $R5 0 emp_fail
      Goto emp_create
    ${EndIf}
    Push $R3
    IntOp $R2 $R2 + 1
    StrCpy $R1 $R3
    Goto emp_find
  emp_create:
    ${While} $R2 > 0
      Pop $R3
      IntOp $R2 $R2 - 1
      System::Call 'kernel32::CreateDirectoryW(w r13, p 0) i.r14'
      System::Call 'kernel32::GetFileAttributesW(w r13) i.r14'
      StrCmp $R4 -1 emp_fail
      IntOp $R5 $R4 & ${FILE_ATTRIBUTE_REPARSE_POINT}
      StrCmp $R5 0 0 emp_fail
      IntOp $R5 $R4 & ${FILE_ATTRIBUTE_DIRECTORY}
      StrCmp $R5 0 emp_fail
    ${EndWhile}
  ClearErrors
  Return
  emp_fail:
    ${While} $R2 > 0
      Pop $R3
      IntOp $R2 $R2 - 1
    ${EndWhile}
  emp_fail_empty:
    SetErrors
FunctionEnd

; Lock $R0 with a protected DACL equivalent to Program Files:
; SYSTEM (FA), BUILTIN\Administrators (FA), BUILTIN\Users (RX / 0x1200a9), OICI.
; Uses Win32 advapi32 APIs directly (no icacls.exe or external NSIS plugin).
Function SetMachineDirAcl
  StrCpy $R1 "${SDDL_MACHINE_DIR}"
  StrCpy $R2 0
  StrCpy $R3 0
  StrCpy $R4 0
  StrCpy $R5 0
  ; SDDL_REVISION_1 = 1
  System::Call 'advapi32::ConvertStringSecurityDescriptorToSecurityDescriptorW(w r11, i 1, *p .r12, p 0) i.r16'
  StrCmp $R6 0 sda_err
  System::Call 'advapi32::GetSecurityDescriptorDacl(p r12, *i .r13, *p .r14, *i .r15) i.r16'
  ${If} $R6 == 0
  ${OrIf} $R3 == 0
  ${OrIf} $R4 == 0
    System::Call 'kernel32::LocalFree(p r12)'
    Goto sda_err
  ${EndIf}
  ; SE_FILE_OBJECT = 1, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION = 0x80000004
  System::Call 'advapi32::SetNamedSecurityInfoW(w r10, i 1, i 0x80000004, p 0, p 0, p r14, p 0) i.r16'
  System::Call 'kernel32::LocalFree(p r12)'
  StrCmp $R6 0 0 sda_err
  ClearErrors
  Return
  sda_err:
    StrCpy $ErrMsg "$(ErrAclFailed)"
    SetErrors
FunctionEnd

Function .onInit
  SetRegView 64
  SetShellVarContext current
  StrCpy $Scope "CurrentUser"
  StrCpy $Previous ""
  StrCpy $Requested ""
  StrCpy $BothScopes 0
  StrCpy $MachineChild 0
  StrCpy $MachineInstalledDir ""
  StrCpy $UserInstalledDir ""
  StrCpy $CreatedMachineDir 0
  StrCpy $CheckNewMachineDir 0
  Call CheckHasCustomDir

  ${GetParameters} $0
  ${GetOptions} $0 "/MachineChild" $1
  ${IfNot} ${Errors}
    ; Elevated child must NEVER accept /D= or any extra parameter.
    StrCmp $HasCustomDir 1 invalid
    ${If} ${Silent}
      StrCmp $0 "/S /AllUsers /MachineChild" 0 invalid
    ${Else}
      StrCmp $0 "/AllUsers /MachineChild" 0 invalid
    ${EndIf}
    StrCpy $Scope "AllUsers"
    StrCpy $MachineChild 1
    ; The consenting administrator might be another account. Never consult its HKCU.
    System::Call 'shell32::IsUserAnAdmin() i .r1'
    StrCmp $1 1 +2
      Goto invalid
    ReadRegStr $2 HKLM "${ARP}" "InstallScope"
    ReadRegStr $3 HKLM "${ARP}" "InstallLocation"
    ${If} $2 == "AllUsers"
    ${AndIf} $3 != ""
      StrCpy $R0 $3
      Call NormalizePath
      ${IfNot} ${Errors}
        ${GetRoot} "$R0" $R1
        ${If} $R0 != "$R1\"
        ${AndIf} $R0 != "$R1"
          Call CheckNoReparseChain
          ${IfNot} ${Errors}
            IfFileExists "$R0\Uninstall.exe" mc_existing
            IfFileExists "$R0\ziplyn.exe" mc_existing
            Goto mc_fresh
            mc_existing:
            StrCpy $Previous "AllUsers"
            StrCpy $MachineInstalledDir $R0
            StrCpy $INSTDIR $R0
            Return
          ${EndIf}
        ${EndIf}
      ${EndIf}
      ClearErrors
    ${EndIf}
    mc_fresh:
    StrCpy $INSTDIR "${MACHINE_DIR}"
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
  ${AndIf} $3 != ""
    StrCpy $R0 $3
    Call NormalizePath
    ${IfNot} ${Errors}
      ${GetRoot} "$R0" $R1
      ${If} $R0 != "$R1\"
      ${AndIf} $R0 != "$R1"
        Call CheckNoReparseChain
        ${IfNot} ${Errors}
          IfFileExists "$R0\Uninstall.exe" machine_found
          IfFileExists "$R0\ziplyn.exe" machine_found
          Goto check_user
          machine_found:
          StrCpy $Previous "AllUsers"
          StrCpy $MachineInstalledDir $R0
          StrCpy $INSTDIR $R0
          ; An explicit machine upgrade must not depend on another account's HKCU.
          StrCmp $Requested "AllUsers" resolved
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ClearErrors
  ${EndIf}
  check_user:
  ReadRegStr $1 HKCU "${ARP}" "UninstallString"
  ${If} $1 != ""
    ReadRegStr $3 HKCU "${ARP}" "InstallLocation"
    ${If} $3 == ""
      ; Older NSIS versions stored only a quoted command, including custom paths.
      StrCpy $4 $1 1
      StrCmp $4 '"' 0 invalid
      StrCpy $4 $1 -1 1
      ${GetParent} "$4" $3
    ${EndIf}
    StrCmp $3 "" invalid
    StrCmp $1 '"$3\Uninstall.exe"' 0 invalid
    ; An orphaned uninstall string alone must not redirect a new install.
    IfFileExists "$3\Uninstall.exe" user_found
    IfFileExists "$3\ziplyn.exe" user_found
    ${If} $Previous == "AllUsers"
      StrCpy $INSTDIR $MachineInstalledDir
    ${ElseIf} $HasCustomDir == 0
      StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Ziplyn"
    ${EndIf}
    Goto resolved
    user_found:
    ${If} $Previous == "AllUsers"
      StrCpy $BothScopes 1
    ${EndIf}
    StrCpy $Previous "CurrentUser"
    StrCpy $UserInstalledDir $3
    StrCpy $INSTDIR $3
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
    ${If} $BothScopes == 1
    ${AndIf} $Scope == "AllUsers"
      StrCpy $INSTDIR $MachineInstalledDir
    ${Else}
      MessageBox MB_ICONSTOP "$(UpgradeHint)" /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}
  ; Silent /AllUsers with explicit /D= MUST already run elevated; never forward /D=.
  ${If} $Scope == "AllUsers"
  ${AndIf} $HasCustomDir == 1
  ${AndIf} ${Silent}
    ; Non-admin silent /AllUsers /D=... must fail immediately; never forward /D=.
    System::Call 'shell32::IsUserAnAdmin() i .r1'
    StrCmp $1 1 +2
      Goto invalid
  ${EndIf}
  ; Ensure default directory reflects chosen scope on fresh installs without /D=.
  ${If} $Scope == "AllUsers"
  ${AndIf} $MachineInstalledDir != ""
  ${AndIf} $Previous == "AllUsers"
    StrCpy $INSTDIR $MachineInstalledDir
  ${ElseIf} $Scope == "AllUsers"
  ${AndIf} $BothScopes == 1
    StrCpy $INSTDIR $MachineInstalledDir
  ${ElseIf} $Scope == "AllUsers"
  ${AndIf} $HasCustomDir == 0
  ${AndIf} $Previous == ""
    StrCpy $INSTDIR "${MACHINE_DIR}"
  ${EndIf}
  Return
  invalid:
    SetErrorLevel 1
    Abort
FunctionEnd

Function WelcomePre
  StrCmp $MachineChild 1 0 +2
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
  ${If} $MachineInstalledDir != ""
    ${NSD_CreateLabel} 12u 44u 95% 14u "$MachineInstalledDir"
  ${Else}
    ${NSD_CreateLabel} 12u 44u 95% 14u "$(AllHint)${MACHINE_DIR}"
  ${EndIf}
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

; Launch interactive elevated child WITHOUT /S and WITHOUT any path parameter.
; Returns without errors if elevated child launched successfully; sets errors if UAC canceled/failed.
Function LaunchInteractiveMachineSetup
  System::Call '*(&w6 "runas") p.r0'
  System::Call '*(&w${NSIS_MAX_STRLEN} "$EXEPATH") p.r1'
  System::Call '*(&w32 "/AllUsers /MachineChild") p.r2'
  ; SHELLEXECUTEINFOW (32-bit NSIS: 60 bytes), SEE_MASK_NOASYNC (0x100), SW_SHOWNORMAL (1).
  System::Call '*(i 60, i 0x100, p $HWNDPARENT, p r0, p r1, p r2, p 0, i 1, p 0, p 0, p 0, p 0, i 0, p 0, p 0) p.r3'
  System::Call 'shell32::ShellExecuteExW(p r3) i.r4'
  System::Free $3
  System::Free $2
  System::Free $1
  System::Free $0
  StrCmp $4 0 lims_failed
  ClearErrors
  Return
  lims_failed:
    SetErrors
FunctionEnd

Function SaveScope
  ${If} $Previous == ""
  ${OrIf} $BothScopes == 1
    ${NSD_GetState} $ChoiceAll $0
    ${If} $0 == ${BST_CHECKED}
      StrCpy $Scope "AllUsers"
    ${Else}
      StrCpy $Scope "CurrentUser"
    ${EndIf}
  ${EndIf}
  ${If} $Scope == "AllUsers"
    ${If} $BothScopes == 1
    ${OrIf} $Previous == "AllUsers"
      StrCpy $INSTDIR $MachineInstalledDir
    ${ElseIf} $HasCustomDir == 0
      StrCpy $INSTDIR "${MACHINE_DIR}"
    ${EndIf}
    ; SaveScope admin check
    System::Call 'shell32::IsUserAnAdmin() i .r0'
    ${If} $0 != 1
      Call LaunchInteractiveMachineSetup
      IfErrors 0 +2
        Abort
      SetErrorLevel 0
      Quit
    ${EndIf}
  ${Else}
    ${If} $BothScopes == 1
    ${OrIf} $Previous == "CurrentUser"
      StrCpy $INSTDIR $UserInstalledDir
    ${ElseIf} $HasCustomDir == 0
      StrCmp $INSTDIR "${MACHINE_DIR}" 0 +2
        StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Ziplyn"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function DirectoryPre
  ; Skip directory page on upgrades (keep existing location).
  ${If} $Previous != ""
    Abort
  ${EndIf}
FunctionEnd

Function DirectoryLeave
  StrCpy $CheckNewMachineDir 0
  ${If} $Scope == "AllUsers"
  ${AndIf} $Previous == ""
    StrCpy $CheckNewMachineDir 1
  ${EndIf}
  Call ValidateInstallPath
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "$ErrMsg" /SD IDOK
    Abort
  ${EndIf}
  ${If} $Scope == "AllUsers"
    Call CheckMachineOwnership
    ${If} ${Errors}
      MessageBox MB_ICONSTOP "$(Conflict)" /SD IDOK
      Abort
    ${EndIf}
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
  StrCpy $R0 $INSTDIR
  Call un.NormalizePath
  IfErrors invalid
  StrCpy $INSTDIR $R0
  ${GetRoot} "$INSTDIR" $R1
  StrCmp $INSTDIR "$R1\" invalid
  StrCmp $INSTDIR "$R1" invalid

  ReadRegStr $0 HKLM "${ARP}" "InstallLocation"
  StrCpy $2 ""
  ${If} $0 != ""
    StrCpy $R0 $0
    Call un.NormalizePath
    ${IfNot} ${Errors}
      StrCpy $2 $R0
    ${EndIf}
    ClearErrors
  ${EndIf}

  ${If} $2 != ""
  ${AndIf} $INSTDIR == $2
    ReadRegStr $0 HKLM "${ARP}" "InstallScope"
    StrCmp $0 "AllUsers" 0 invalid
    ReadRegStr $0 HKLM "${ARP}" "UninstallString"
    StrCmp $0 '"$INSTDIR\Uninstall.exe"' 0 invalid
    StrCpy $R0 $INSTDIR
    Call un.CheckNoReparseChain
    IfErrors invalid
    System::Call 'shell32::IsUserAnAdmin() i .r1'
    ${If} $1 != 1
      StrCmp $MachineChild 1 invalid
      StrCpy $0 "/MachineChild"
      IfSilent 0 +2
        StrCpy $0 "/S /MachineChild"
      ClearErrors
      ExecShell "runas" "$INSTDIR\Uninstall.exe" "$0"
      IfErrors invalid
      Quit
    ${EndIf}
    StrCpy $Scope "AllUsers"
    SetShellVarContext all
  ${Else}
    StrCmp $MachineChild 1 invalid
    !insertmacro CheckPersonalToken
    ReadRegStr $0 HKCU "${ARP}" "InstallLocation"
    StrCmp $0 "" invalid
    StrCpy $R0 $0
    Call un.NormalizePath
    IfErrors invalid
    StrCmp $R0 $INSTDIR 0 invalid
    ReadRegStr $0 HKCU "${ARP}" "InstallScope"
    StrCmp $0 "CurrentUser" 0 invalid
    ReadRegStr $0 HKCU "${ARP}" "UninstallString"
    StrCmp $0 '"$INSTDIR\Uninstall.exe"' 0 invalid
    StrCpy $R0 $INSTDIR
    Call un.CheckNoReparseChain
    IfErrors invalid
  ${EndIf}
  Return
  invalid:
    MessageBox MB_ICONSTOP "$(UnFailed)" /SD IDOK
    SetErrorLevel 1
    Abort
FunctionEnd
