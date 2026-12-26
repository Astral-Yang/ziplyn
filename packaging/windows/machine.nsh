; All-users installation is classic only. No user profile, UserChoice,
; per-user AppX registration or execution of ziplyn.exe under the admin token.
!define CLASSIC_ID "{E8A31B20-4C6F-4F92-9A51-7C1D8E30B407}"
!define SERVER "Software\Classes\CLSID\${CLASSIC_ID}\InprocServer32"
!define HANDLER "Software\Classes\AllFilesystemObjects\shellex\ContextMenuHandlers\Ziplyn"
!define CAPS "Software\Ziplyn\Capabilities"
!define APPS "Software\RegisteredApplications"
!define OPEN '"$INSTDIR\ziplyn.exe" --association "%1"'

!macro FileType Verb Ext Icon
  !define ID "Ziplyn.${Ext}"
  !define CLASS "Software\Classes\${ID}"
  !define OPENWITH "Software\Classes\.${Ext}\OpenWithProgids"
  !if "${Verb}" == "Check"
    !insertmacro CheckValue "${CLASS}\shell\open\command" "" '${OPEN}'
    !insertmacro CheckValue "${CLASS}\DefaultIcon" "" '"$INSTDIR\ziplyn.exe",-${Icon}'
    !insertmacro CheckValue "${CAPS}\FileAssociations" ".${Ext}" "${ID}"
  !else if "${Verb}" == "Install"
    WriteRegStr HKLM "${CLASS}" "" "${Ext} Archive"
    WriteRegStr HKLM "${CLASS}\DefaultIcon" "" '"$INSTDIR\ziplyn.exe",-${Icon}'
    WriteRegStr HKLM "${CLASS}\shell\open\command" "" '${OPEN}'
    WriteRegStr HKLM "${OPENWITH}" "${ID}" ""
    WriteRegStr HKLM "${CAPS}\FileAssociations" ".${Ext}" "${ID}"
  !else if "${Verb}" == "RemoveCapabilities"
    ReadRegStr $0 HKLM "${CAPS}\FileAssociations" ".${Ext}"
    ${If} $0 == "${ID}"
      DeleteRegValue HKLM "${CAPS}\FileAssociations" ".${Ext}"
    ${EndIf}
  !else
    ReadRegStr $0 HKLM "${CLASS}\shell\open\command" ""
    ${If} $0 == '${OPEN}'
      DeleteRegValue HKLM "${OPENWITH}" "${ID}"
      DeleteRegKey /ifempty HKLM "${OPENWITH}"
      DeleteRegValue HKLM "${CLASS}\shell\open\command" ""
      DeleteRegKey /ifempty HKLM "${CLASS}\shell\open\command"
      DeleteRegKey /ifempty HKLM "${CLASS}\shell\open"
      DeleteRegKey /ifempty HKLM "${CLASS}\shell"
      ReadRegStr $0 HKLM "${CLASS}\DefaultIcon" ""
      ${If} $0 == '"$INSTDIR\ziplyn.exe",-${Icon}'
        DeleteRegValue HKLM "${CLASS}\DefaultIcon" ""
        DeleteRegKey /ifempty HKLM "${CLASS}\DefaultIcon"
      ${EndIf}
      ReadRegStr $0 HKLM "${CLASS}" ""
      ${If} $0 == "${Ext} Archive"
        DeleteRegValue HKLM "${CLASS}" ""
      ${EndIf}
      DeleteRegKey /ifempty HKLM "${CLASS}"
    ${EndIf}
  !endif
  !undef OPENWITH
  !undef CLASS
  !undef ID
!macroend

; Same order as ziplark-core EXTENSIONS / ziplyn.rc.
!macro FileTypes Verb
  !insertmacro FileType ${Verb} zip 101
  !insertmacro FileType ${Verb} 7z 102
  !insertmacro FileType ${Verb} rar 103
  !insertmacro FileType ${Verb} tar 104
  !insertmacro FileType ${Verb} gz 105
  !insertmacro FileType ${Verb} bz2 106
  !insertmacro FileType ${Verb} xz 107
  !insertmacro FileType ${Verb} zst 108
  !insertmacro FileType ${Verb} lz4 109
  !insertmacro FileType ${Verb} tgz 110
  !insertmacro FileType ${Verb} tbz2 111
  !insertmacro FileType ${Verb} txz 112
  !insertmacro FileType ${Verb} tzst 113
  !insertmacro FileType ${Verb} tlz4 114
  !insertmacro FileType ${Verb} iso 115
  !insertmacro FileType ${Verb} deb 116
  !insertmacro FileType ${Verb} rpm 117
  !insertmacro FileType ${Verb} cpio 118
  !insertmacro FileType ${Verb} ar 119
  !insertmacro FileType ${Verb} cab 120
  !insertmacro FileType ${Verb} xar 121
  !insertmacro FileType ${Verb} pkg 122
  !insertmacro FileType ${Verb} jar 123
  !insertmacro FileType ${Verb} apk 124
  !insertmacro FileType ${Verb} whl 125
  !insertmacro FileType ${Verb} nupkg 126
  !insertmacro FileType ${Verb} crx 127
  !insertmacro FileType ${Verb} cbz 128
  !insertmacro FileType ${Verb} cbr 129
  !insertmacro FileType ${Verb} cb7 130
  !insertmacro FileType ${Verb} cbt 131
  !insertmacro FileType ${Verb} cpgz 132
!macroend

!macro CheckValue Key Name Expected
  ReadRegStr $0 HKLM "${Key}" "${Name}"
  ${If} $0 != ""
  ${AndIf} $0 != '${Expected}'
    Goto foreign
  ${EndIf}
!macroend

Function CheckMachineOwnership
  !insertmacro CheckValue "${SERVER}" "" "$INSTDIR\ziplyn_shell_ext.dll"
  !insertmacro CheckValue "${HANDLER}" "" "${CLASSIC_ID}"
  !insertmacro CheckValue "${APPS}" "Ziplyn" "${CAPS}"
  !insertmacro CheckValue "${CAPS}" "ApplicationIcon" '"$INSTDIR\ziplyn.exe",0'
  !insertmacro FileTypes Check
  ClearErrors
  Return
  foreign:
    SetErrors
FunctionEnd

Function RegisterMachine
  ClearErrors
  WriteRegStr HKLM "${CAPS}" "ApplicationName" "Ziplyn"
  WriteRegStr HKLM "${CAPS}" "ApplicationDescription" "Browse, create and extract archives"
  WriteRegStr HKLM "${CAPS}" "ApplicationIcon" '"$INSTDIR\ziplyn.exe",0'
  !insertmacro FileTypes Install
  WriteRegStr HKLM "${APPS}" "Ziplyn" "${CAPS}"
  WriteRegStr HKLM "${SERVER}" "ThreadingModel" "Apartment"
  WriteRegStr HKLM "${SERVER}" "" "$INSTDIR\ziplyn_shell_ext.dll"
  IfErrors done
  WriteRegStr HKLM "${HANDLER}" "" "${CLASSIC_ID}"
  done:
FunctionEnd

Function un.UnregisterMachine
  ReadRegStr $0 HKLM "${SERVER}" ""
  ${If} $0 == "$INSTDIR\ziplyn_shell_ext.dll"
    ReadRegStr $0 HKLM "${HANDLER}" ""
    ${If} $0 == "${CLASSIC_ID}"
      DeleteRegValue HKLM "${HANDLER}" ""
      DeleteRegKey /ifempty HKLM "${HANDLER}"
    ${EndIf}
    DeleteRegValue HKLM "${SERVER}" ""
    ReadRegStr $0 HKLM "${SERVER}" "ThreadingModel"
    ${If} $0 == "Apartment"
      DeleteRegValue HKLM "${SERVER}" "ThreadingModel"
    ${EndIf}
    DeleteRegKey /ifempty HKLM "${SERVER}"
    DeleteRegKey /ifempty HKLM "Software\Classes\CLSID\${CLASSIC_ID}"
  ${EndIf}
  !insertmacro FileTypes Uninstall
  ReadRegStr $0 HKLM "${CAPS}" "ApplicationIcon"
  ${If} $0 == '"$INSTDIR\ziplyn.exe",0'
    ReadRegStr $0 HKLM "${APPS}" "Ziplyn"
    ${If} $0 == "${CAPS}"
      DeleteRegValue HKLM "${APPS}" "Ziplyn"
    ${EndIf}
    !insertmacro FileTypes RemoveCapabilities
    DeleteRegKey /ifempty HKLM "${CAPS}\FileAssociations"
    DeleteRegValue HKLM "${CAPS}" "ApplicationIcon"
    DeleteRegValue HKLM "${CAPS}" "ApplicationName"
    DeleteRegValue HKLM "${CAPS}" "ApplicationDescription"
    DeleteRegKey /ifempty HKLM "${CAPS}"
    DeleteRegKey /ifempty HKLM "Software\Ziplyn"
  ${EndIf}
  ; A failed deletion must not leave an active server pointing at removed files.
  ReadRegStr $0 HKLM "${SERVER}" ""
  ClearErrors
  ${If} $0 == "$INSTDIR\ziplyn_shell_ext.dll"
    SetErrors
  ${EndIf}
FunctionEnd
